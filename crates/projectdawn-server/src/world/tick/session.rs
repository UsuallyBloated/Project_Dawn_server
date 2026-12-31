//! Connections coming and going: connects and disconnects (step 2), the GM audit flush
//! (3-bis), heartbeat timeouts and the linkdead reaper (4 and 4-bis), the logout save and
//! the graceful shutdown.

use super::*;
use std::collections::hash_map::Entry;

/// What a player is told when the server shuts down cleanly (a deploy or any
/// `systemctl stop`/`restart`) and their character was saved. Rides
/// `KickCode::Restart`, sent only after the save landed so it is true.
pub(super) const SHUTDOWN_MESSAGE: &str =
    "The world is being restarted. Your progress has been saved; please log in again in a minute.";

/// The same, for a player whose save did not land within the shutdown budget.
pub(super) const SHUTDOWN_UNSAVED_MESSAGE: &str =
    "The world is being restarted. Your last few moments could not be saved; please log in again in a minute.";

/// How long a clean shutdown keeps retrying saves that failed, inside
/// systemd's 20 s `TimeoutStopSec`.
pub(super) const SHUTDOWN_SAVE_BUDGET: Duration = Duration::from_secs(12);

/// How often a logout whose save did not fully land is retried.
pub(super) const PENDING_SAVE_RETRY: Duration = Duration::from_secs(1);

/// How long a failing logout save is retried before it is given up (logged
/// as an error) and the account may log in again, to its last saved state.
/// That state is whole (drops, trades and loot are saved as they happen), so
/// giving up loses progress but cannot duplicate anything; holding the
/// account forever would lock the player out for the life of the process.
pub(super) const PENDING_SAVE_GIVE_UP: Duration = Duration::from_secs(120);

/// Move a connection's queued audit entries into `out` as `gm_actions` rows.
/// Commands refused over budget are summarized as one `audit_overflow` row,
/// written at most once a second per connection (`force` writes it now: the
/// connection is leaving), so a flood is recorded as a flood without the
/// summary itself becoming a write per tick.
pub(super) fn collect_gm_audit(
    conn: &mut PerConnection,
    now: Instant,
    force: bool,
    out: &mut Vec<db::GmActionRow>,
) {
    let (actor_account, target_char) = (conn.account_id, conn.char_id);
    for entry in conn.gm_audit.drain(..) {
        out.push(db::GmActionRow {
            actor_account,
            target_char,
            command: entry.command.to_string(),
            args: entry.args,
        });
    }
    if conn.gm_cmd_refused > 0 {
        let due = force
            || conn
                .gm_overflow_row_at
                .is_none_or(|t| now.saturating_duration_since(t).as_secs_f32() >= 1.0);
        if due {
            out.push(db::GmActionRow {
                actor_account,
                target_char,
                command: "audit_overflow".to_string(),
                args: format!("refused={}", conn.gm_cmd_refused),
            });
            conn.gm_cmd_refused = 0;
            conn.gm_overflow_row_at = Some(now);
        }
    }
}

/// Write collected audit rows in one transaction. A failed write is logged
/// with its rows and dropped; the per-command info lines in the server log
/// remain as the fallback record.
pub(super) async fn write_gm_audit(pool: &SqlitePool, rows: &[db::GmActionRow]) {
    if rows.is_empty() {
        return;
    }
    if let Err(e) = db::record_gm_actions(pool, rows).await {
        tracing::error!(error = %e, rows = ?rows, "gm audit write failed — rows dropped");
    }
}

/// Full disconnect cleanup, shared by the immediate clean-disconnect path and
/// the linkdead reaper sweep: despawn the player body (and any surviving pet)
/// for AOI peers, drop the player from the grid, remove them from their group,
/// then remove the connection and flush its dirty state to the DB.
///
/// Safe to call for a `client_id` that isn't in `connections` (a refused
/// duplicate login never inserted): every step degrades to a no-op. Does NOT
/// call `server.disconnect` — the transport is already torn down by the time
/// we get here on either path.
#[allow(clippy::too_many_arguments)] // the tick loop's state, passed piecewise
pub(super) async fn reap_connection(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    aoi: &mut AoiGrid,
    enemies: &mut HashMap<EntityId, Entity>,
    group_manager: &mut GroupManager,
    loot_bags: &mut HashMap<EntityId, LootBag>,
    pool: &SqlitePool,
    client_id: ClientId,
    now: std::time::Instant,
    pending_saves: &mut Vec<PendingSave>,
    air_ledger: &mut super::breath::AirLedger,
    cooldown_ledger: &mut super::cooldown_ledger::CooldownLedger,
    account_ledger: &mut super::account_ledger::AccountLedger,
) {
    // Track 7: remove the leaver from the AOI grid BEFORE computing recipients
    // so entities_visible_from gives the correct set of peers who could see
    // this player. Send EntityDespawn only to that AOI-visible set.
    let despawn_info = connections
        .get(&client_id)
        .filter(|c| c.in_world)
        .map(|c| (c.char_id as u64, c.aoi_cell));
    if let Some((entity_id, leaver_cell)) = despawn_info {
        aoi.remove(entity_id, leaver_cell);
        let visible_peers = aoi.entities_visible_from(leaver_cell);
        let peer_ids: Vec<ClientId> = connections
            .iter()
            .filter(|(id, c)| **id != client_id && c.in_world && visible_peers.contains(*id))
            .map(|(id, _)| *id)
            .collect();
        for peer_id in peer_ids {
            handlers::send_entity_despawn(server, peer_id, entity_id);
        }
        // How hurt its warder is, before the pets go: a relog is no healing.
        if let Some(conn) = connections.get_mut(&client_id) {
            super::cooldown_ledger::note_warder(conn, enemies, now);
        }
        // Despawn any pet still alive (no-op if linkdead already dropped it).
        despawn_owned_pets(server, connections, aoi, enemies, entity_id, client_id, now);
        // Their DoTs end with them (spell batch step 5): a logout pays
        // nothing for what was left ticking. A linkdead body keeps its DoTs
        // for the linger, since it is still in the world to be killed. And
        // with what they did to a creature ends their claim to it, as a death
        // or a port ends it: until 2026-12-31 whoever had done most to it and
        // had gone had the kill, and those who finished it neither what it
        // left nor any experience.
        let others: Vec<ClientId> = connections
            .iter()
            .filter(|(id, c)| **id != client_id && c.in_world)
            .map(|(id, _)| *id)
            .collect();
        for mob in wipe_hate(enemies, &[entity_id]) {
            handlers::fan_out_entity_target(server, &others, mob, None);
        }
        // And any PvP DoT they left on a player.
        for bearer in clear_player_dots_from(connections, &[entity_id]) {
            if let Some(conn) = connections.get(&bearer) {
                handlers::fan_out_buff_snapshot(server, &others, conn);
            }
        }
    }

    // Track 6 sub-task 5 — remove the leaver from their group. If the group
    // dissolves (one member left), notify them too. The rest of the roster
    // gets a fresh GroupRoster.
    super::looting::settle_turns(loot_bags, connections, group_manager, client_id);
    if let Some((gid, remaining, dissolved)) = group_manager.leave(client_id) {
        if dissolved {
            // Group dissolved. Survivors (0 or 1) get an empty roster so their
            // HUD clears. The leaver's transport is already torn down.
            handlers::fan_group_ended(server, &remaining, gid);
        } else {
            // The survivors get the new roster and the panel-row seed.
            handlers::fan_current_roster(server, connections, group_manager, gid);
        }
    }

    if let Some(mut conn) = connections.remove(&client_id) {
        // A body that leaves short of air comes back short of it, from its
        // lobby too: its login took what it owed out of the ledger. (Asked of
        // bodies in the world alone, a diver out of air had a fresh breath for
        // a login, a quit from the lobby and a login; the review of
        // 2026-12-23.)
        super::breath::note_departure(air_ledger, &conn);
        // And what it still has on cooldown: a relog was a fresh set of
        // cooldowns (the review of 2026-12-23).
        super::cooldown_ledger::note_departure(cooldown_ledger, &conn, now);
        // And its account's budgets, and whether it quit out of a fight.
        super::account_ledger::note_departure(account_ledger, &conn, now);
        // Whatever the audit queue still holds goes out with the connection.
        // The per-tick flush runs before the reaps, so this is normally
        // empty; it is here so a dev command handled in the same pass as a
        // disconnect can never have run unrecorded.
        let mut audit_rows = Vec::new();
        collect_gm_audit(&mut conn, Instant::now(), true, &mut audit_rows);
        write_gm_audit(pool, &audit_rows).await;

        // The moment the character left, for NO RENT items (purged at the
        // next login once thirty minutes have passed). Every departure comes
        // through here: a clean logout, or a linkdead body at the end of its
        // linger (the clean shutdown stamps its own). A crash writes nothing,
        // which only ever spares the items.
        if let Err(e) = db::set_logged_out_at(pool, conn.char_id, unix_now_secs()).await {
            tracing::warn!(char_id = conn.char_id, error = %e, "set_logged_out_at failed");
        }
        // One last save for the road, through the same flush as the checkpoint.
        // A character whose save did not fully land is NOT dropped: it waits in
        // `pending_saves`, retried every PENDING_SAVE_RETRY, and its account's
        // relogin is refused until it lands. Dropping it (as this used to)
        // lost everything since the last checkpoint, and letting the player
        // back in early would load the older saved state over it.
        if !persistence::flush_connection(pool, &mut conn, "logout").await {
            tracing::error!(
                char_id = conn.char_id,
                "logout save incomplete; queued for retry, relogin held until it lands"
            );
            pending_saves.push(PendingSave {
                conn,
                since: Instant::now(),
            });
        }
    }
}

/// The clean end of the world loop (a stop signal). Every character in the
/// world (linkdead bodies and the logout retry queue included) is saved first,
/// failed saves retried until `SHUTDOWN_SAVE_BUDGET`; the queued GM audit rows
/// are written; then each connected player is told the world is restarting,
/// with the line that is true for them (saved or not), and every connection is
/// closed. Returns how many characters could not be saved. systemd allows
/// 20 s (`TimeoutStopSec`); a healthy shutdown takes well under a second.
pub(super) async fn shut_down_world(
    server: &mut RenetServer,
    transport: &mut WorldTransport,
    connections: &mut HashMap<ClientId, PerConnection>,
    pending_saves: &mut [PendingSave],
    pool: &SqlitePool,
) -> u32 {
    tracing::info!(
        connections = connections.len(),
        pending_saves = pending_saves.len(),
        "stop signal: saving everyone and closing the world"
    );
    let mut audit_rows = Vec::new();
    for conn in connections.values_mut() {
        collect_gm_audit(conn, Instant::now(), true, &mut audit_rows);
    }
    write_gm_audit(pool, &audit_rows).await;

    let deadline = Instant::now() + SHUTDOWN_SAVE_BUDGET;
    loop {
        let mut all_saved = true;
        for conn in connections
            .values_mut()
            .chain(pending_saves.iter_mut().map(|p| &mut p.conn))
        {
            if persistence::has_unsaved_state(conn)
                && !persistence::flush_connection(pool, conn, "shutdown").await
            {
                all_saved = false;
            }
        }
        if all_saved || Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // A shutdown is a departure for everyone in the world: stamp the logout
    // time NO RENT items are judged by, as a logout does.
    for conn in connections.values() {
        if let Err(e) = db::set_logged_out_at(pool, conn.char_id, unix_now_secs()).await {
            tracing::warn!(char_id = conn.char_id, error = %e, "set_logged_out_at failed at shutdown");
        }
    }

    let mut unsaved = 0u32;
    for conn in connections
        .values()
        .chain(pending_saves.iter().map(|p| &p.conn))
    {
        if persistence::has_unsaved_state(conn) {
            unsaved += 1;
            tracing::error!(
                char_id = conn.char_id,
                "shutdown save incomplete; progress since the last save is lost"
            );
        }
    }
    for (client_id, conn) in connections.iter() {
        if conn.linkdead_since.is_some() {
            continue;
        }
        let line = if persistence::has_unsaved_state(conn) {
            SHUTDOWN_UNSAVED_MESSAGE
        } else {
            SHUTDOWN_MESSAGE
        };
        handlers::send_kick(server, *client_id, KickCode::Restart, line);
    }

    // A few ticks of transport service so the reliable kicks are delivered
    // (and resent if one was lost), then close every connection. The clock
    // before the transport, as in the live loop.
    for _ in 0..5 {
        transport.send_packets(server);
        tokio::time::sleep(TICK_DT).await;
        server.update(TICK_DT);
        if let Err(e) = transport.update(server) {
            tracing::warn!(error = %e, "transport update error during shutdown");
        }
    }
    transport.send_packets(server);
    transport.disconnect_all(server);
    tracing::info!(
        saved = connections.len() + pending_saves.len() - unsaved as usize,
        unsaved,
        "world closed"
    );
    unsaved
}

pub(super) fn client_id_to_char(client_id: ClientId) -> i64 {
    // ClientId in renet 2.0 is `pub type ClientId = u64;`. We minted it as
    // char_id (i64) cast to u64; cast back. Positive ids roundtrip cleanly.
    client_id as i64
}

/// Whether an account that comes to the world's door now is looked at: not
/// within `LOGINS_APART` of the last time it was. One that is not is no reason
/// to wait longer.
fn may_knock(logins: &mut HashMap<i64, Instant>, account: i64, now: Instant) -> bool {
    logins.retain(|_, last| now.saturating_duration_since(*last) < LOGINS_APART);
    match logins.entry(account) {
        Entry::Occupied(_) => false,
        Entry::Vacant(door) => {
            door.insert(now);
            true
        }
    }
}

/// What a login hears when the database will not say who it is. Never that it
/// is banned: it may well not be.
const COULD_NOT_LOAD: &str =
    "The server could not load your character. Please try again in a moment.";

pub(super) async fn handle_transport_events(
    world: &mut WorldState,
    _q: &mut Intents,
    now: Instant,
    transport: &WorldTransport,
) {
    let WorldState {
        cfg,
        pool,
        server,
        connections,
        turned_away,
        logins,
        aoi,
        pending_saves,
        enemies,
        group_manager,
        loot_bags,
        terrain,
        air_ledger,
        cooldown_ledger,
        account_ledger,
        ..
    } = world;
    // 2. Drain transport-level events (Connected/Disconnected).
    while let Some(event) = server.get_event() {
        match event {
            ServerEvent::ClientConnected { client_id } => {
                // Come and gone in one tick: there is nobody to load.
                let Some(user_data) = transport.user_data(client_id) else {
                    tracing::debug!(client_id, "a login was gone again before it was seen");
                    continue;
                };
                let account_id = crate::world::account_in(&user_data);
                crate::journal::belongs_to(client_id, account_id as u64);
                if !may_knock(logins, account_id, now) {
                    tracing::debug!(client_id, account_id, "logins too close together");
                    server.disconnect(client_id);
                    continue;
                }
                // The renet ClientId equals the ConnectToken's `client_id`,
                // which the auth handler set to `char_id`.
                let char_id = client_id_to_char(client_id);
                tracing::info!(
                    client_id,
                    char_id,
                    account_id,
                    "client connected (transport)"
                );

                match db::load_character(pool, char_id).await {
                    Ok(spawn) => {
                        if spawn.account_id != account_id {
                            tracing::warn!(
                                expected_account = account_id,
                                actual_account = spawn.account_id,
                                char_id,
                                "ConnectToken account_id mismatch — kicking"
                            );
                            turn_away(
                                &mut *turned_away,
                                client_id,
                                KickCode::Unknown,
                                "account/char mismatch",
                                None,
                            );
                            continue;
                        }
                        // Banker slice 2 — one character per account in-world.
                        // If the account is already connected, REFUSE this new
                        // login and leave the existing session untouched. We
                        // never force-disconnect the session already playing:
                        // "log in again to boot your other session" is a known
                        // grief / force-off vector (Lineage II). Denying the new
                        // login also keeps the account-shared vault trivially
                        // single-owner. Tradeoff: after an UNCLEAN disconnect the
                        // player waits for the stale session to time out before
                        // reconnecting; a clean logout frees the account at once.
                        if let Some(existing) =
                            connections.values().find(|c| c.account_id == account_id)
                        {
                            // If the existing session is lingering linkdead, the
                            // soonest a fresh relogin can succeed is when its window
                            // elapses; hand the client that countdown. A LIVE session
                            // (not linkdead) has no countdown — the player must log
                            // that one out first.
                            let reconnect_after_secs = existing.linkdead_since.map(|t| {
                                LINKDEAD_SECS
                                    .saturating_sub(now.duration_since(t))
                                    .as_secs() as u32
                            });
                            tracing::info!(
                                account_id,
                                char_id,
                                ?reconnect_after_secs,
                                "duplicate login refused — account already in-world"
                            );
                            // The EQ phrasing, plus a "try again in ~Ns"
                            // estimate when the existing session is lingering
                            // linkdead (computed once at kick time; a live
                            // session has no countdown — the player must log it
                            // out first). The structured `reconnect_after_secs`
                            // is also sent for a future live-ticking client UI.
                            let reason = match reconnect_after_secs {
                                Some(secs) => format!(
                                    "You already have a character in this world. You can try again in about {secs}s."
                                ),
                                None => {
                                    "You already have a character in this world.".to_string()
                                }
                            };
                            turn_away(
                                &mut *turned_away,
                                client_id,
                                KickCode::DuplicateLogin,
                                &reason,
                                reconnect_after_secs,
                            );
                            continue;
                        }
                        // It quit while somebody it had struck could still
                        // have struck it back (account_ledger.rs). The end of
                        // the line is the one above's: the client puts its own
                        // countdown in the place of it.
                        if let Some(to_go) =
                            super::account_ledger::kept_out_for(account_ledger, account_id, now)
                        {
                            let secs = to_go.as_secs_f32().ceil() as u32;
                            tracing::info!(
                                account_id,
                                char_id,
                                secs,
                                "relogin refused — the account quit out of a fight with a player"
                            );
                            turn_away(
                                &mut *turned_away,
                                client_id,
                                KickCode::DuplicateLogin,
                                &format!(
                                    "You left in the middle of a fight with another player. You can try again in about {secs}s."
                                ),
                                Some(secs),
                            );
                            continue;
                        }
                        // The account's last character is still being saved
                        // (its logout save failed and waits in the retry
                        // queue). Letting it in now would load the older
                        // saved state, and the retry would then write over
                        // whatever this session did.
                        // No countdown: when the save lands is not known, and
                        // the client draws one as "log in again in N s".
                        if pending_saves
                            .iter()
                            .any(|p| p.conn.account_id == account_id)
                        {
                            tracing::warn!(
                                account_id,
                                char_id,
                                "relogin refused — the last session's save is still pending"
                            );
                            turn_away(
                                &mut *turned_away,
                                client_id,
                                KickCode::DuplicateLogin,
                                "Your last session is still being saved. Please try again in a moment.",
                                None,
                            );
                            continue;
                        }
                        // A ban holds at world connect too. Banning purges
                        // the account's sessions and session redemption
                        // refuses a banned account, but a connect token
                        // minted just BEFORE the ban is still valid for its
                        // short life; this is what stops it at the door.
                        // Fails closed: if the flag cannot be read, refuse.
                        let standing = match db::account_standing(pool, account_id).await {
                            Ok(standing) => standing,
                            Err(e) => {
                                tracing::error!(account_id, char_id, error = %e,
                                    "could not read the account's standing at connect — refusing");
                                turn_away(
                                    &mut *turned_away,
                                    client_id,
                                    KickCode::Unknown,
                                    COULD_NOT_LOAD,
                                    None,
                                );
                                continue;
                            }
                        };
                        // A GM by the token AND by the database. The token's
                        // word alone outlives the right: the handshake carries
                        // it, and an answer recorded while the account was a GM
                        // is taken for as long as the server runs.
                        let is_gm = crate::world::gm_in(&user_data) && standing.gm;
                        if standing.banned {
                            tracing::info!(
                                account_id,
                                char_id,
                                "banned account refused at world connect"
                            );
                            turn_away(
                                &mut *turned_away,
                                client_id,
                                KickCode::BannedNow,
                                "This account is banned.",
                                None,
                            );
                            continue;
                        }
                        // Load the persisted stores: inventory, skill
                        // scores, the two item vaults (personal and
                        // account-shared), the server-held spell bar and
                        // the last logout time (migration 0015). Any
                        // failure REFUSES the login. Playing on with an
                        // empty store is not harmless: the next save
                        // rewrites the table from memory, so a transient
                        // read error (a busy database) would wipe the real
                        // inventory, the skills, the whole account bank or
                        // the spell bar, and an empty unseeded bar would
                        // invite the client to seed it again without the
                        // memorize.
                        let loaded = async {
                            let inv = db::load_inventory(pool, char_id).await?;
                            let skills = db::load_skills(pool, char_id).await?;
                            let bank = db::load_bank_items(pool, char_id).await?;
                            let acct = db::load_account_bank_items(pool, account_id).await?;
                            let gems = db::load_spell_gems(pool, char_id).await?;
                            let logged_out_at = db::load_logged_out_at(pool, char_id).await?;
                            Ok::<_, crate::error::DbError>((
                                inv,
                                skills,
                                bank,
                                acct,
                                gems,
                                logged_out_at,
                            ))
                        }
                        .await;
                        let (
                            inv_rows,
                            skill_rows,
                            bank_item_rows,
                            account_bank_item_rows,
                            (gem_rows, gems_seeded),
                            logged_out_at,
                        ) = match loaded {
                            Ok(rows) => rows,
                            Err(e) => {
                                tracing::error!(account_id, char_id, error = %e,
                                        "could not load the character's stores at connect — refusing");
                                turn_away(
                                    &mut *turned_away,
                                    client_id,
                                    KickCode::Unknown,
                                    COULD_NOT_LOAD,
                                    None,
                                );
                                continue;
                            }
                        };
                        let mut fresh = PerConnection::from_spawn(spawn, now);
                        // Standing on the ground as it is now, clear of
                        // whatever stands on it now, whatever the save holds
                        // (the terrain and the scenery may have changed since).
                        let saved = fresh.pos;
                        fresh.pos = terrain.obstacles().place_player(terrain, fresh.pos);
                        // A body saved in the water comes back at its depth
                        // (the placement put it on the bed), with the air it
                        // left with. One on a deck over the water stands on the
                        // deck: its floor is higher than a body there floats.
                        if (fresh.pos.x - saved.x).abs() < 1e-3
                            && (fresh.pos.z - saved.z).abs() < 1e-3
                        {
                            let float = terrain
                                .float_height(fresh.pos.x, fresh.pos.z)
                                .filter(|float| fresh.pos.y <= *float);
                            if let Some(float) = float {
                                fresh.pos.y = saved.y.clamp(fresh.pos.y, float);
                            }
                        }
                        super::breath::note_return(air_ledger, &mut fresh);
                        super::cooldown_ledger::note_return(cooldown_ledger, &mut fresh, now);
                        super::account_ledger::note_return(account_ledger, &mut fresh);
                        fresh.fizzles = cfg.fizzles;
                        fresh.panic_probe = cfg.panic_probe.clone();
                        connections.insert(client_id, fresh);
                        // Set the real AOI cell from spawn position +
                        // populate the inventory snapshot. Track 14.2:
                        // run the stat recompute pass so persisted
                        // equipped items reapply their max-HP / armor /
                        // stat bonuses before the EnterWorld snapshot
                        // fans the resource update.
                        if let Some(conn) = connections.get_mut(&client_id) {
                            // from_spawn only sees the character.
                            conn.is_gm = is_gm;
                            if is_gm {
                                tracing::info!(account_id, char_id, "GM account connected");
                            }
                            conn.aoi_cell = aoi::cell_for(conn.pos.x, conn.pos.z);
                            conn.inventory = inventory::PlayerInventory::from_rows(&inv_rows);
                            conn.bank_items = inventory::ItemVault::from_rows(
                                inventory::VaultKind::Personal,
                                &bank_item_rows,
                            );
                            conn.account_bank_items = inventory::ItemVault::from_rows(
                                inventory::VaultKind::Shared,
                                &account_bank_item_rows,
                            );
                            let _ = inventory::recompute_equipped_stats(conn);
                            // Track 18.1 — seed all three skill maps
                            // with starting values (untrained classes
                            // get 0; trainable classes get the L1 cap)
                            // and then overlay persisted rows. New
                            // characters with no DB rows still wind
                            // up with the full key set populated; the
                            // GDScript autoloads expect this shape.
                            skills::seed_starting_scores(conn);
                            for row in &skill_rows {
                                let map = match row.kind.as_str() {
                                    "weapon" => Some(&mut conn.weapon_skills),
                                    "armor" => Some(&mut conn.armor_skills),
                                    "casting" => Some(&mut conn.casting_skills),
                                    "utility" => Some(&mut conn.utility_skills),
                                    _ => None,
                                };
                                if let Some(m) = map {
                                    m.insert(row.key.clone(), row.score);
                                }
                            }
                            conn.spell_gems = gem_rows.into_iter().collect();
                            conn.spell_gems_seeded = gems_seeded;
                            // NO RENT: out for thirty minutes or more, its
                            // NO RENT items are gone (the bank's too, so a
                            // vault is no way to keep them). Marked dirty
                            // so the next checkpoint writes the loss.
                            let away = logged_out_at.map(|t| unix_now_secs() - t);
                            if away.is_some_and(|a| a >= items::NO_RENT_AFTER_SECS) {
                                let mut gone = conn.inventory.purge_no_rent();
                                gone.extend(conn.bank_items.purge_no_rent());
                                gone.extend(conn.account_bank_items.purge_no_rent());
                                if !gone.is_empty() {
                                    conn.inventory_dirty = true;
                                    conn.bank_items_dirty = true;
                                    conn.account_bank_items_dirty = true;
                                    let stacks = gone.len();
                                    let detail = Some(format!("away {} s", away.unwrap_or(0)));
                                    for (path, count) in gone {
                                        conn.ledger(ledger::item_event(
                                            ItemAction::NoRent,
                                            &path,
                                            count,
                                            -i64::from(count),
                                            detail.clone(),
                                        ));
                                    }
                                    tracing::info!(
                                        char_id,
                                        gone = stacks,
                                        away_secs = away,
                                        "NO RENT items purged at login"
                                    );
                                }
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(char_id, error = %e, "failed to load character");
                        // Only one that is gone is told so. (Nobody ever read
                        // this before 2026-12-31: the disconnect that followed
                        // it threw it away.)
                        let why = match e {
                            crate::error::DbError::NotFound => "character not found",
                            crate::error::DbError::Sqlx(_) => COULD_NOT_LOAD,
                        };
                        turn_away(&mut *turned_away, client_id, KickCode::Unknown, why, None);
                    }
                }
            }
            ServerEvent::ClientDisconnected { client_id, reason } => {
                tracing::debug!(client_id, ?reason, "client disconnected (transport)");

                // A login that was refused has gone. Because client_id ==
                // char_id, a body may be lingering linkdead under the same id
                // (the same character's, whose player tried to come back too
                // soon): this is no business of that body's. Marking it
                // linkdead again would start its half minute over, and let a
                // player keep it from the reaper by logging in again and again.
                if turned_away.remove(&client_id).is_some() {
                    continue;
                }
                // The body has been linkdead for a while, and this is not the
                // end of its session: its player knocked again too soon
                // (`may_knock`) and was sent away without a word, or it was
                // dropped for a panic (`drop_panicked`) and this is the
                // transport saying so as well. Its half minute runs on.
                let body = connections.get(&client_id);
                if body.is_some_and(|c| c.linkdead_since.is_some()) {
                    tracing::debug!(client_id, "the body is linkdead already");
                    continue;
                }
                if body.is_some() {
                    tracing::info!(client_id, ?reason, "client disconnected (transport)");
                }

                // Camp + linkdead: a CLEAN leave (Quit Game, or a completed
                // /camp — both set `clean_disconnect`) reaps the body at once.
                // An UNCLEAN drop (crash, killed client, network loss) instead
                // marks the connection linkdead: the body stays in `connections`
                // with `in_world = true`, so it remains in the targeting
                // snapshots (vulnerable) and the AOI grid (peers keep seeing it).
                // The reaper sweep removes it once LINKDEAD_SECS elapse. A
                // connection not in `connections` counts as clean — the reap is
                // then a no-op.
                // A body still in mid-air is never clean, however it asked to
                // leave: it lingers until it lands and takes its damage (the
                // fall design's ledger, row 4), so quitting is no way out of a
                // fall. Judged here and not at the Disconnect message, because
                // the movement step runs after that handler and could still
                // carry the body over an edge in the same tick.
                let (clean, quit_in_the_air) = connections
                    .get(&client_id)
                    .map(|c| {
                        let airborne = c.vertical.airborne;
                        (
                            c.clean_disconnect && !airborne,
                            c.clean_disconnect && airborne,
                        )
                    })
                    .unwrap_or((true, false));
                if quit_in_the_air {
                    tracing::info!(
                        client_id,
                        "clean leave in mid-air: the body lingers to land first"
                    );
                }
                if clean {
                    reap_connection(
                        &mut *server,
                        &mut *connections,
                        &mut *aoi,
                        &mut *enemies,
                        &mut *group_manager,
                        &mut *loot_bags,
                        pool,
                        client_id,
                        now,
                        &mut *pending_saves,
                        &mut *air_ledger,
                        &mut *cooldown_ledger,
                        &mut *account_ledger,
                    )
                    .await;
                } else {
                    go_linkdead(
                        &mut *server,
                        &mut *connections,
                        &mut *aoi,
                        &mut *enemies,
                        client_id,
                        now,
                    );
                }
            }
        }
    }
}

/// A login that was refused and is not gone yet.
pub(super) struct TurnedAway {
    /// What it is to be told, until it has been: the code, the reason, and in
    /// how many seconds it may try again.
    why: Option<(KickCode, String, Option<u32>)>,
    /// When it was refused, and from then on when it was told.
    since: Instant,
}

/// Refuses a login. Nothing it sends is read (`intake::drain_messages`), and
/// `see_out_the_turned_away` tells it why and closes it.
fn turn_away(
    turned_away: &mut HashMap<ClientId, TurnedAway>,
    client_id: ClientId,
    code: KickCode,
    reason: &str,
    reconnect_after_secs: Option<u32>,
) {
    let refused = TurnedAway {
        why: Some((code, reason.to_string(), reconnect_after_secs)),
        // From now and not from the top of the tick, which a database that
        // would not answer may have held up for longer than anybody is given.
        since: Instant::now(),
    };
    turned_away.insert(client_id, refused);
}

/// Step 4-ter: the logins that were refused are told why, and `KICK_FLUSH_GRACE`
/// later disconnected, whether or not they have gone by themselves. Not at once:
/// a disconnect throws away what is waiting to be sent, and the player would see
/// a lost connection where the reason should be.
///
/// Told once something of theirs has come, which says that they know they are
/// in. The word that they are can be lost on the way, and the library says it
/// again only while nothing else is sent to them, so a reason sent at once kept
/// it from them: they waited fifteen seconds and were told that the server had
/// not answered (found by a review, 2026-12-31). One that says nothing at all is
/// told anyway, after as long.
///
/// Until 2026-12-31 the server waited for the client to go. A modified one that
/// stayed, and answered the session's keep-alives, held one of the world's
/// `MAX_CLIENTS` places until a restart, where neither a ban nor the heartbeat
/// could reach it.
pub(super) fn see_out_the_turned_away(
    server: &mut RenetServer,
    turned_away: &mut HashMap<ClientId, TurnedAway>,
    now: Instant,
    transport: &WorldTransport,
) {
    for (client_id, refused) in turned_away.iter_mut() {
        let waited = now.saturating_duration_since(refused.since) >= KICK_FLUSH_GRACE;
        match refused.why.take() {
            Some((code, reason, again_in)) if waited || transport.heard_from(*client_id) => {
                handlers::send_kick_with_reconnect(server, *client_id, code, &reason, again_in);
                refused.since = now;
            }
            None if waited => server.disconnect(*client_id),
            not_yet => refused.why = not_yet,
        }
    }
}

/// Mark a connection whose transport is gone without a clean leave as
/// linkdead: the body stays in the world (vulnerable, still seen by peers)
/// until the reaper removes and saves it once LINKDEAD_SECS elapse. (One that
/// had not entered the world has no body there: the reaper takes it this
/// tick.)
fn go_linkdead(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    aoi: &mut AoiGrid,
    enemies: &mut HashMap<EntityId, Entity>,
    client_id: ClientId,
    now: Instant,
) {
    // Despawn the pet now — a linkdead player can't command it,
    // and an orphaned warder still chasing mobs is worse than a
    // brief gap. Group membership is KEPT for the window so a
    // short drop doesn't double-vanish the player from the roster
    // (the reaper removes them from the group at the end).
    let owner_entity = connections
        .get(&client_id)
        .filter(|c| c.in_world)
        .map(|c| c.char_id as u64);
    if let Some(owner_entity) = owner_entity {
        if let Some(conn) = connections.get_mut(&client_id) {
            super::cooldown_ledger::note_warder(conn, enemies, now);
        }
        despawn_owned_pets(
            server,
            connections,
            aoi,
            enemies,
            owner_entity,
            client_id,
            now,
        );
    }
    if let Some(conn) = connections.get_mut(&client_id) {
        conn.linkdead_since = Some(now);
        // Linkdead governs from here: drop any in-progress
        // /camp so the camp sweep doesn't also try to complete
        // it and race the linkdead reaper.
        conn.camp_since = None;
        // Freeze the body so it doesn't keep drifting on its
        // last movement intent (the movement-integration step
        // also reads no direction for a linkdead body; this is
        // belt-and-suspenders). A body dropped in mid-air still
        // falls and lands (fall.rs): only its heading is frozen.
        conn.latest_direction = Vec3f::ZERO;
        tracing::info!(
            char_id = conn.char_id,
            linger_secs = if conn.in_world {
                LINKDEAD_SECS.as_secs()
            } else {
                0
            },
            "client linkdead — body lingers (vulnerable) before reap"
        );
    }
}

/// The ids of every connection in the world (linkdead bodies included: they
/// are still in the world to be seen and killed).
pub(super) fn in_world_ids(connections: &HashMap<ClientId, PerConnection>) -> Vec<ClientId> {
    connections
        .iter()
        .filter(|(_, c)| c.in_world)
        .map(|(id, _)| *id)
        .collect()
}

/// Step 3-bis: drop every client whose message handling panicked this tick.
/// `intake::handle_batch` has already put its connection back as it was
/// before the batch and discarded what the batch asked for, so its state is
/// whole and it leaves as a cut cable: the transport goes and the body
/// lingers linkdead, vulnerable, and is saved at the reap like any unclean
/// drop. A panic undoes nothing earlier (a death stays a death) and is no
/// faster way out of a fight than pulling the cable. The transport's own
/// disconnect event then finds the body already linkdead and ignores it.
pub(super) fn drop_panicked(world: &mut WorldState, q: &mut Intents, now: Instant) {
    let WorldState {
        server,
        connections,
        aoi,
        enemies,
        ..
    } = world;
    for client_id in std::mem::take(&mut q.panicked) {
        server.disconnect(client_id);
        go_linkdead(
            &mut *server,
            &mut *connections,
            &mut *aoi,
            &mut *enemies,
            client_id,
            now,
        );
    }
}

pub(super) async fn flush_gm_audit(world: &mut WorldState, _q: &mut Intents, now: Instant) {
    let WorldState {
        pool, connections, ..
    } = world;
    // 3-bis. GM action audit flush. A dev/GM command runs only if
    //    `authorize_dev_cmd` queued its row, and the rows are written
    //    here, straight after the message drain (`reap_connection`
    //    flushes its own connection too, so a command handled in the
    //    same pass as a disconnect is still recorded). One transaction
    //    for the tick. The write volume is bounded over TIME, not just
    //    per tick, by the per-connection command budget: after its burst
    //    a flooding GM client is held to GM_CMD_REFILL_PER_SEC rows a
    //    second plus one overflow summary, and the commands it is refused
    //    do not run.
    let mut audit_rows: Vec<db::GmActionRow> = Vec::new();
    for conn in connections.values_mut() {
        collect_gm_audit(conn, now, false, &mut audit_rows);
    }
    write_gm_audit(pool, &audit_rows).await;
}

pub(super) fn reap_timed_out(world: &mut WorldState, q: &mut Intents, now: Instant) {
    let WorldState {
        server,
        connections,
        ..
    } = world;
    let Intents { to_disconnect, .. } = q;
    // 4. App-layer heartbeat timeout — catches frozen game windows that
    //    transport-level keepalive doesn't notice. Skip connections that
    //    are already lingering linkdead: their transport is gone, so
    //    re-flagging them would just spam disconnect every tick while the
    //    reaper below counts down their window.
    for (client_id, conn) in connections.iter() {
        if conn.linkdead_since.is_some() {
            continue;
        }
        if conn.is_app_idle(now) {
            tracing::info!(
                char_id = conn.char_id,
                "app-layer heartbeat timeout — disconnecting"
            );
            to_disconnect.push(*client_id);
        } else if conn
            .kicked_at
            .is_some_and(|t| now.duration_since(t) >= KICK_FLUSH_GRACE)
        {
            // The ban sweep sent this connection its Kick a moment ago;
            // the message has had time to arrive, so drop the transport
            // whether or not the client left by itself. The next tick's
            // disconnect event takes the character out by the ordinary
            // unclean-exit path (linger, final save, reap).
            tracing::info!(char_id = conn.char_id, "kicked connection dropped");
            to_disconnect.push(*client_id);
        }
    }

    for client_id in to_disconnect.iter() {
        server.disconnect(*client_id);
    }
}

pub(super) async fn reap_linkdead(world: &mut WorldState, _q: &mut Intents, now: Instant) {
    let WorldState {
        pool,
        server,
        connections,
        aoi,
        pending_saves,
        enemies,
        group_manager,
        loot_bags,
        air_ledger,
        cooldown_ledger,
        account_ledger,
        ..
    } = world;
    // 4-bis. Linkdead reaper. A connection marked linkdead on an unclean
    //        disconnect lingers (vulnerable) for LINKDEAD_SECS, then we run
    //        the full disconnect cleanup. renet already dropped its
    //        transport, so reap_connection does NOT call server.disconnect
    //        again — it just despawns, flushes, and removes.
    let to_reap: Vec<ClientId> = connections
        .iter()
        .filter(|(_, c)| c.linkdead_expired(now, LINKDEAD_SECS))
        .map(|(id, _)| *id)
        .collect();
    for client_id in to_reap {
        tracing::info!(client_id, "linkdead window elapsed — reaping");
        reap_connection(
            &mut *server,
            &mut *connections,
            &mut *aoi,
            &mut *enemies,
            &mut *group_manager,
            &mut *loot_bags,
            pool,
            client_id,
            now,
            &mut *pending_saves,
            &mut *air_ledger,
            &mut *cooldown_ledger,
            &mut *account_ledger,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    // The connect token's user_data layout is a contract between
    // mint_connect_token (packs) and these parsers (read): account_id LE in
    // bytes [0..8], is_gm at byte [8]. If the layout drifts, GM access breaks
    // silently, so pin it.
    #[test]
    fn user_data_roundtrips_account_id_and_gm_flag() {
        use crate::world::{account_in, character_in, gm_in, packed};
        let mut ud = packed(12345, true, 678);
        assert_eq!(ud[..9], [0x39, 0x30, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!((account_in(&ud), character_in(&ud)), (12345, 678));
        assert!(gm_in(&ud));
        ud[8] = 0;
        assert!(!gm_in(&ud));
    }

    /// One token lets the same address in again and again until it runs out,
    /// and every login is a handful of reads in the middle of a tick.
    #[test]
    fn an_account_is_looked_at_once_in_a_while() {
        use super::*;
        let mut logins = HashMap::new();
        let t = Instant::now();
        assert!(may_knock(&mut logins, 1, t));
        assert!(may_knock(&mut logins, 2, t), "another account");
        let almost = t + LOGINS_APART - Duration::from_millis(1);
        for again in [t, almost] {
            assert!(!may_knock(&mut logins, 1, again));
        }
        // Knocking too soon is no reason to wait longer.
        assert!(may_knock(&mut logins, 1, t + LOGINS_APART));
        assert_eq!(logins.len(), 1, "and nobody is remembered for good");
    }

    /// Somebody who is refused reads why, also when the word that they are in
    /// was lost on the way to them, and is out of the world soon after. A
    /// modified client that never says a word is told, and goes, all the same.
    /// Fails with the reason sent in the tick of the refusal.
    #[test]
    fn a_refused_login_reads_why_on_a_link_that_loses_packets() {
        use super::*;
        use crate::world::fuzzing::wire::{Peer, World};
        const WHY: &str = "You already have a character in this world.";
        for (what, loses, speaks) in [
            ("a good link", false, true),
            ("one that loses the word", true, true),
            ("one who never speaks", false, false),
        ] {
            let mut world = World::new();
            let mut peer = Peer::of(1, 1, world.at);
            if speaks {
                peer.says(vec![1]);
            }
            let mut turned_away = HashMap::new();
            let (start, mut heard) = (Instant::now(), Vec::new());
            let (mut refused_at, mut gone_at) = (None, None);
            for tick in 0..100 {
                let now = start + TICK_DT * tick;
                peer.turn();
                world.turn();
                let is_in = world.server.is_connected(1);
                if is_in && refused_at.is_none() {
                    refused_at = Some(now);
                    turn_away(&mut turned_away, 1, KickCode::DuplicateLogin, WHY, Some(12));
                    if loses {
                        peer.loses_what_has_come();
                    }
                }
                see_out_the_turned_away(&mut world.server, &mut turned_away, now, &world.transport);
                heard.extend(peer.has_heard());
                if refused_at.is_some() && !is_in {
                    gone_at = Some(now);
                    break;
                }
            }
            let reasons: Vec<String> = heard
                .iter()
                .map(|bytes| {
                    bincode::serde::decode_from_slice::<protocol::world::ServerWorldMsg, _>(
                        bytes,
                        bincode::config::standard(),
                    )
                })
                .filter_map(|read| match read.expect("a message of ours").0 {
                    protocol::world::ServerWorldMsg::Kick { reason, .. } => Some(reason),
                    _ => None,
                })
                .collect();
            assert_eq!(reasons, [WHY], "{what}");
            let stayed = gone_at.expect("gone") - refused_at.expect("refused");
            assert!(stayed <= KICK_FLUSH_GRACE * 5 / 2, "{what}: {stayed:?}");
        }
    }

    /// A pulled cable is no healing either: the link that drops takes the
    /// owner's pets out of the world at once, and how hurt the warder was is
    /// written down first. The reap half a minute later finds no warder to ask
    /// and must leave the note alone. Fails with the note taken out of
    /// `go_linkdead`, or put after the pets go.
    #[test]
    fn a_dropped_link_notes_how_hurt_the_warder_was() {
        use super::*;
        const OWNER: ClientId = 7;
        let now = Instant::now();
        let mut server = RenetServer::new(crate::world::connection_config());
        let mut aoi = AoiGrid::new();
        let mut owner = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
        owner.char_id = OWNER as i64;
        owner.in_world = true;
        let mut connections = HashMap::from([(OWNER, owner)]);
        let template = pet_templates::lookup("warder").expect("the warder");
        let mut warder = Entity::from_pet_summon(OWNER, Vec3f::ZERO, template, now);
        warder.hp = warder.max_hp * 0.4;
        aoi.insert(warder.id, aoi::cell_for(0.0, 0.0));
        let mut enemies = HashMap::from([(warder.id, warder)]);

        go_linkdead(
            &mut server,
            &mut connections,
            &mut aoi,
            &mut enemies,
            OWNER,
            now,
        );
        assert!(
            enemies.values().all(|e| !e.is_alive()),
            "nobody commands a pet from a dropped link"
        );
        let noted = |c: &HashMap<ClientId, PerConnection>| {
            super::super::cooldown_ledger::warder_share(c[&OWNER].warder_whole_at, now)
        };
        assert!(
            (noted(&connections) - 0.4).abs() < 1e-3,
            "{}",
            noted(&connections)
        );

        // The reap's own look at it, with the warder gone.
        let conn = connections.get_mut(&OWNER).expect("the lingering body");
        super::super::cooldown_ledger::note_warder(conn, &enemies, now);
        assert!((noted(&connections) - 0.4).abs() < 1e-3, "the note stays");
    }
}
