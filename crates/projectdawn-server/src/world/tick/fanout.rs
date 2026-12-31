//! Fan-outs to other players: a joiner's seed of everything in view (step 4a), this
//! tick's queued cast, combat, buff, jump and death events (4b to 4f), and the audience
//! helpers the other steps share (say range, despawn and cell-crossing recipients).

use super::*;

/// How much of a player's channel the bodies and bags lying about must leave
/// free: half of it. A message past the channel's limit ends the connection,
/// and both lie in whatever number players leave them, so a heap in the square
/// cut off everybody who logged in beside it or walked up to it (found by a
/// review, 2026-12-30). What there is no room for is not shown.
const LITTER_ROOM: usize = 32 * 1024;

/// What a player's own bodies must leave free, with what is on them, and a bag
/// something was taken from that is within their reach: a quarter.
const OWN_LITTER_ROOM: usize = 16 * 1024;

/// What the word that a bag or a body is out of sight must leave free. Six
/// bytes each, so it takes a heap of thousands to come to this; one that was
/// not told would leave a picture of the thing behind for good.
const HIDE_ROOM: usize = 8 * 1024;

/// Shows `client`, who stands at `pos`, the loot bags and the bodies among
/// `ids` (they share an id partition), as many as there is room for
/// (`litter_in_order`): its own bodies with what is on them, so that they can
/// be looted. For what has come in sight at a login or a cell crossing.
pub(super) fn show_litter(
    server: &mut RenetServer,
    client: ClientId,
    pos: Vec3f,
    ids: impl IntoIterator<Item = EntityId>,
    loot_bags: &HashMap<EntityId, LootBag>,
    corpses: &HashMap<EntityId, crate::world::corpses::Corpse>,
) {
    show_litter_leaving(LITTER_ROOM, server, client, pos, ids, loot_bags, corpses);
}

/// `show_litter`, with `kept_free` of the client's channel left over by what is
/// not its own.
fn show_litter_leaving(
    kept_free: usize,
    server: &mut RenetServer,
    client: ClientId,
    pos: Vec3f,
    ids: impl IntoIterator<Item = EntityId>,
    loot_bags: &HashMap<EntityId, LootBag>,
    corpses: &HashMap<EntityId, crate::world::corpses::Corpse>,
) {
    let to = std::slice::from_ref(&client);
    for id in litter_in_order(client, pos, ids, loot_bags, corpses) {
        if let Some(corpse) = corpses.get(&id) {
            let own = corpse.owner_char == client as i64;
            let kept_free = if own { OWN_LITTER_ROOM } else { kept_free };
            if handlers::room_for(server, client, kept_free) {
                handlers::fan_out_corpse_spawn(server, to, corpse);
                if own {
                    handlers::send_corpse_contents(server, client, corpse);
                }
            }
        } else if let Some(bag) = loot_bags.get(&id) {
            if handlers::room_for(server, client, kept_free) {
                handlers::fan_out_loot_bag_spawn(server, to, bag);
            }
        }
    }
}

/// Shows a loot bag, new or with something taken from it, to those of
/// `recipients` who have room for it. Dropping things for ever, or taking one
/// at a time out of a heap, fills nobody's channel.
pub(super) fn show_bag(server: &mut RenetServer, recipients: &[ClientId], bag: &LootBag) {
    show_what_is_left(server, &HashMap::new(), recipients, &[], bag);
}

/// `show_bag`, for a bag something was taken from: to whoever took it whatever
/// room they have, and to the others within reach of it while a quarter of
/// theirs is left. Any of them may have its window open, and names what they
/// take next by its row there.
pub(super) fn show_what_is_left(
    server: &mut RenetServer,
    connections: &HashMap<ClientId, PerConnection>,
    recipients: &[ClientId],
    takers: &[ClientId],
    bag: &LootBag,
) {
    let at_it = |c: &PerConnection| c.pos.distance_to(bag.pos) <= LOOT_PICKUP_RANGE;
    let kept_free = |id: &ClientId| match connections.get(id) {
        _ if takers.contains(id) => 0,
        Some(conn) if at_it(conn) => OWN_LITTER_ROOM,
        _ => LITTER_ROOM,
    };
    let to: Vec<ClientId> = recipients
        .iter()
        .copied()
        .filter(|id| handlers::room_for(server, *id, kept_free(id)))
        .collect();
    handlers::fan_out_loot_bag_spawn(server, &to, bag);
}

/// Tells `client` that the bag or body `id` is out of its sight, if there is
/// room: leaving a heap behind fills no channel either.
pub(super) fn hide_litter(server: &mut RenetServer, client: ClientId, id: EntityId) {
    if handlers::room_for(server, client, HIDE_ROOM) {
        handlers::send_entity_despawn(server, client, id);
    }
}

/// How much of a player's channel is free once they have caught up: all but an
/// eighth, which is more than an ordinary moment has under way.
const CAUGHT_UP_ROOM: usize = 56 * 1024;

/// How long after they were last short of room they are taken to have caught up.
///
/// What has reached them is acknowledged, and its room free again, while their
/// own program may still be holding it back behind something that was lost, for
/// as long as that takes to be sent again (150 ms, and as long once more each
/// time it is lost). And it holds as much as the channel does and no more:
/// shown everything twice behind one lost message, it gives up the connection.
const CAUGHT_UP_AFTER: Duration = Duration::from_secs(1);

/// The least time between two showings of everything to one player.
const SHOWN_AGAIN_EVERY: Duration = Duration::from_secs(5);

/// What bags and other people's bodies leave free when everything is shown
/// again: what talk needs, and more than anything else does. The nearest of
/// them, then, and no more. Beside a heap that filled their share of the
/// channel each time, a player was short of room the moment they had been
/// shown it, was shown it again five seconds later, and never heard what was
/// said to them in between.
const LITTER_ROOM_AGAIN: usize = handlers::TALK_ROOM;

/// Tells the players who fell behind what is in their view again, once they
/// have caught up. The last step of a tick.
///
/// What a player is only shown is left out while half of their channel is under
/// way (`handlers::show`, `show_bag`), and most of it is told once, when it
/// changes: a bar would go on showing the health of a fight long over, and the
/// bag of their own kill would never be there. Room only shrinks between the
/// top of a tick, when what has arrived is read, and its end. So whoever has
/// had something left out in it is short of room now, and no list of what it
/// was has to be kept.
pub(super) fn show_again(world: &mut WorldState, now: Instant) {
    let WorldState {
        server,
        connections,
        aoi,
        enemies,
        loot_bags,
        corpses,
        group_manager,
        ..
    } = world;
    show_those_who_caught_up(
        server,
        connections,
        aoi,
        enemies,
        loot_bags,
        corpses,
        group_manager,
        now,
    );
}

/// `show_again` on the parts of the world it reads.
#[allow(clippy::too_many_arguments)]
fn show_those_who_caught_up(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    aoi: &AoiGrid,
    enemies: &HashMap<EntityId, Entity>,
    loot_bags: &HashMap<EntityId, LootBag>,
    corpses: &HashMap<EntityId, crate::world::corpses::Corpse>,
    group_manager: &GroupManager,
    now: Instant,
) {
    let mut caught_up: Vec<ClientId> = Vec::new();
    let ago = |t: Instant, least: Duration| now.duration_since(t) >= least;
    for (cid, conn) in connections.iter_mut().filter(|(_, c)| c.in_world) {
        if !handlers::room_for(server, *cid, handlers::SHOW_ROOM) {
            conn.fell_behind = Some(now);
        } else if conn.fell_behind.is_some_and(|t| ago(t, CAUGHT_UP_AFTER))
            && conn
                .shown_again_at
                .is_none_or(|t| ago(t, SHOWN_AGAIN_EVERY))
            && handlers::room_for(server, *cid, CAUGHT_UP_ROOM)
        {
            conn.fell_behind = None;
            conn.shown_again_at = Some(now);
            caught_up.push(*cid);
        }
    }
    for cid in caught_up {
        let Some(conn) = connections.get(&cid) else {
            continue;
        };
        let to = std::slice::from_ref(&cid);
        let in_view = aoi.entities_visible_from(conn.aoi_cell);
        let group = group_manager.group_of(cid);
        if let Some(g) = group {
            handlers::send_roster(server, connections, g, to);
        }
        let mate = |id: &ClientId| group.is_some_and(|g| g.members.contains(id));
        for (id, other) in connections.iter() {
            if *id != cid && other.in_world && (in_view.contains(id) || mate(id)) {
                handlers::fan_out_resources(server, to, other);
                handlers::fan_out_buff_snapshot(server, to, other);
                handlers::fan_out_entity_target(server, to, *id, other.current_target);
            }
        }
        for entity in enemies.values().filter(|e| e.is_alive()) {
            if in_view.contains(&entity.id) || entity.owner == Some(cid) {
                handlers::fan_out_health_update(server, to, entity.id, entity.hp, entity.max_hp);
                handlers::fan_out_entity_target(server, to, entity.id, entity.target);
                fan_out_pet_buff_snapshot(server, to, entity);
            }
        }
        show_litter_leaving(
            LITTER_ROOM_AGAIN,
            server,
            cid,
            conn.aoi_pos(),
            in_view,
            loot_bags,
            corpses,
        );
        tracing::debug!(client_id = cid, "shown what is in view again");
    }
}

/// The bags and bodies among `ids` in the order in which there is room for
/// them: `client`'s own bodies, then other people's from the nearest to `pos`
/// outward, then the bags the same. Bodies before bags, because a body is what
/// somebody is raised from and an account leaves few of them
/// (`corpses::MAX_OLD_CORPSES_PER_ACCOUNT`), while one client can drop bags by
/// the hundred.
fn litter_in_order(
    client: ClientId,
    pos: Vec3f,
    ids: impl IntoIterator<Item = EntityId>,
    loot_bags: &HashMap<EntityId, LootBag>,
    corpses: &HashMap<EntityId, crate::world::corpses::Corpse>,
) -> Vec<EntityId> {
    let mut seen: Vec<(u8, f32, EntityId)> = ids
        .into_iter()
        .filter_map(|id| match (corpses.get(&id), loot_bags.get(&id)) {
            (Some(c), _) if c.owner_char == client as i64 => Some((0, 0.0, id)),
            (Some(c), _) => Some((1, c.pos.distance_to(pos), id)),
            (None, Some(b)) => Some((2, b.pos.distance_to(pos), id)),
            (None, None) => None,
        })
        .collect();
    seen.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    seen.into_iter().map(|(_, _, id)| id).collect()
}

/// The room: every in-world player within `SAY_RANGE` of `speaker`, never the
/// speaker. What a `/say` and the eating emote reach (the jump relay reaches
/// the jumper's AOI view instead, since 2026-10-29: a jump is seen, not
/// heard). Written keep-only-when-in-range, so a non-finite position hears
/// nothing.
pub(super) fn say_recipients(
    speaker: ClientId,
    connections: &HashMap<ClientId, PerConnection>,
) -> Vec<ClientId> {
    let Some(from) = connections.get(&speaker) else {
        return Vec::new();
    };
    connections
        .iter()
        .filter(|(id, c)| {
            **id != speaker && c.in_world && c.pos.distance_to(from.pos) <= crate::world::SAY_RANGE
        })
        .map(|(id, _)| *id)
        .collect()
}

/// Who is told what becomes of an entity (what is on it, that it is gone for
/// real): the in-world players who can see its cell, plus a pet's owner wherever
/// they are (`pet_owner_cid`).
pub(super) fn seen_by(
    visible: &std::collections::HashSet<EntityId>,
    in_world: &[ClientId],
    entity: &Entity,
) -> Vec<ClientId> {
    let owner_cid = pet_owner_cid(entity);
    in_world
        .iter()
        .copied()
        .filter(|cid| visible.contains(cid) || owner_cid == Some(*cid))
        .collect()
}

/// Fan what an enemy or pet crossing an AOI cell implies: in-world players in
/// the cells its 3x3 neighbourhood gained get its spawn message, players in
/// the cells it lost get an EntityDespawn. Mirror of the player cell-change
/// fan-out in step 5b. Without it a mob chasing into view only ever streamed
/// Position for an id the client was never given a spawn for, which the
/// client drops (it has no name, level or hp to build a placeholder from), so
/// the mob stayed invisible until a re-enter. Callers pass live entities:
/// only alive ones take the AI pass that moves them between cells. A pet's
/// owner is left out of both lists: they never lost it.
pub(super) fn fan_entity_cell_crossing(
    server: &mut RenetServer,
    aoi: &AoiGrid,
    connections: &HashMap<ClientId, PerConnection>,
    entity: &Entity,
    gained_cells: &[aoi::Cell],
    lost_cells: &[aoi::Cell],
) {
    let owner_cid = pet_owner_cid(entity);
    let in_world_players = |cells: &[aoi::Cell]| -> Vec<ClientId> {
        aoi.entities_in_cells(cells.iter())
            .into_iter()
            .filter(|id| IdKind::of(*id) == IdKind::Player)
            .map(|id| id as ClientId)
            .filter(|cid| owner_cid != Some(*cid))
            .filter(|cid| connections.get(cid).is_some_and(|c| c.in_world))
            .collect()
    };
    handlers::fan_out_entity_spawn(server, &in_world_players(gained_cells), entity);
    for cid in in_world_players(lost_cells) {
        handlers::send_entity_despawn(server, cid, entity.id);
    }
}

pub(super) fn seed_joiners(world: &mut WorldState, q: &mut Intents, now: Instant) {
    let WorldState {
        server,
        connections,
        aoi,
        enemies,
        loot_bags,
        corpses,
        vehicles,
        terrain,
        ..
    } = world;
    let Intents {
        to_disconnect,
        newly_in_world,
        ..
    } = q;
    // 4a. EntitySpawn fan-out for clients that just sent `EnterWorld`.
    //     Each new client gets an EntitySpawn for every in_world peer;
    //     each in_world peer gets an EntitySpawn for the new client.
    //     Subject itself skipped — `ConnectOk` is the new client's
    //     own-spawn signal. Reliable channel ⇒ no race-induced lost
    //     spawns.
    for new_id in newly_in_world.iter() {
        // Skip if the new client got disconnected in this same tick
        // (handle_message returned Disconnect on a later message).
        if to_disconnect.contains(new_id) {
            continue;
        }
        if !connections.contains_key(new_id) {
            continue;
        }
        // Track 7: insert the new player into the AOI grid so
        // entities_visible_from returns the correct neighbourhood.
        // peer_ids is filtered to AOI-visible peers only: they're
        // the ones who received EntitySpawn for the new player and
        // should also seed their state in return.
        if let Some(conn) = connections.get(new_id) {
            aoi.insert(conn.char_id as u64, conn.aoi_cell);
        }
        let visible_to_new = connections
            .get(new_id)
            .map(|c| aoi.entities_visible_from(c.aoi_cell))
            .unwrap_or_default();
        // The vehicles in view first (they are not in the grid: each carries
        // its cell), so a vehicle's spawn reaches the joiner before the
        // spawn of anyone aboard it.
        if let Some(new_cell) = connections.get(new_id).map(|c| c.aoi_cell) {
            for vehicle in vehicles.values() {
                if aoi.can_see(new_cell, vehicle.cell) {
                    handlers::send_vehicle_spawn(
                        &mut *server,
                        std::slice::from_ref(new_id),
                        vehicle,
                    );
                }
            }
        }
        let peer_ids: Vec<ClientId> = connections
            .iter()
            .filter(|(id, c)| *id != new_id && c.in_world && visible_to_new.contains(*id))
            .map(|(id, _)| *id)
            .collect();
        // New client → existing peers. Mirror of the "Existing peers
        // → new client" loop below: each existing peer needs EntitySpawn
        // PLUS the new joiner's last-known resource / cast / buff state.
        // Without the cached-state half, a peer who's already in_world
        // when the new client's first ResourceUpdate fans out (step 4b)
        // drops the broadcast (no spawn data yet), and the new client
        // looks like 0/0 HP/MP/Stamina on the existing peer's target
        // frame until the next natural broadcast. Seed at EnterWorld
        // closes that race.
        if let Some(new_conn) = connections.get(new_id) {
            for peer_id in &peer_ids {
                handlers::send_entity_spawn(&mut *server, *peer_id, new_conn);
                handlers::fan_out_resources(&mut *server, std::slice::from_ref(peer_id), new_conn);
                if !new_conn.cast_spell_name.is_empty() {
                    if let Some(set_at) = new_conn.cast_set_at {
                        let elapsed = now.duration_since(set_at).as_secs_f32();
                        let remaining = new_conn.cast_total_duration - elapsed;
                        if remaining > 0.0 {
                            handlers::fan_out_cast_start(
                                &mut *server,
                                std::slice::from_ref(peer_id),
                                new_conn.char_id as u64,
                                new_conn.cast_spell_name.clone(),
                                remaining,
                            );
                        }
                    }
                }
                handlers::fan_out_buff_snapshot(
                    &mut *server,
                    std::slice::from_ref(peer_id),
                    new_conn,
                );
            }
        }
        // Existing peers → new client.
        for peer_id in &peer_ids {
            if let Some(peer_conn) = connections.get(peer_id) {
                handlers::send_entity_spawn(&mut *server, *new_id, peer_conn);
                // Seed the new client with each existing peer's last-
                // known resources (Track 4). No-op for peers that
                // haven't broadcast yet; their values land naturally on
                // the next ResourceUpdate fan-out.
                handlers::fan_out_resources(&mut *server, std::slice::from_ref(new_id), peer_conn);
                // Seed cast bar if a peer is mid-cast. Server estimates
                // remaining time from `cast_set_at`; if it's already
                // elapsed (peer's CastComplete just hasn't arrived yet,
                // or the cast was abandoned without a Fail), skip the
                // seed and let the natural broadcasts catch up.
                if !peer_conn.cast_spell_name.is_empty() {
                    if let Some(set_at) = peer_conn.cast_set_at {
                        let elapsed = now.duration_since(set_at).as_secs_f32();
                        let remaining = peer_conn.cast_total_duration - elapsed;
                        if remaining > 0.0 {
                            handlers::fan_out_cast_start(
                                &mut *server,
                                std::slice::from_ref(new_id),
                                peer_conn.char_id as u64,
                                peer_conn.cast_spell_name.clone(),
                                remaining,
                            );
                        }
                    }
                }
                // Seed buff snapshot. Sends empty list if the peer has
                // explicitly broadcast "no buffs" (i.e. cleared), so
                // the new client doesn't see stale buffs from the
                // peer's own cache state.
                handlers::fan_out_buff_snapshot(
                    &mut *server,
                    std::slice::from_ref(new_id),
                    peer_conn,
                );
            }
        }
        // Round-7B fix — seed the new joiner with PetSpawn for every
        // *existing* pet owned by a visible peer. Without this, a
        // pet auto-summoned before the new client entered world
        // never reaches them — the auto-summon's fan_out_pet_spawn
        // only targets `in_world_recipients_now`, which doesn't
        // include the not-yet-arrived player. Playtest report:
        // Boring saw Fun's pet but Fun never saw Boring's pet,
        // and the asymmetry tracked back to spawn ordering.
        for (entity_id, entity) in enemies.iter() {
            if !entity.is_pet() || !entity.is_alive() {
                continue;
            }
            let Some(owner_id) = entity.owner else {
                continue;
            };
            // Keyed on the PET's own cell (`visible_to_new` is every id
            // in the joiner's 3x3), the same key step 6b Positions and
            // the cell-crossing fans use. Keying on the owner's cell
            // instead left a joiner either holding a ghost pet it never
            // got Positions for (owner near, pet far) or receiving
            // Positions for a pet it had no spawn for (owner far, pet
            // near).
            if !visible_to_new.contains(entity_id) {
                continue;
            }
            handlers::fan_out_pet_spawn(&mut *server, std::slice::from_ref(new_id), entity, None);
            tracing::debug!(
                new_client = *new_id,
                pet_id = *entity_id,
                owner = owner_id,
                "EnterWorld seeded existing pet to new client"
            );
        }
        // Track 13.2 — seed the new joiner with their own inventory
        // snapshot. Private message; peers don't see it. Always
        // fans (even if the snapshot is empty) so the client knows
        // when the seed is complete and can flip into "render
        // from server state" mode.
        if let Some(new_conn) = connections.get(new_id) {
            let entries = new_conn.inventory.to_snapshot_entries();
            handlers::send_inventory_snapshot(&mut *server, *new_id, entries);
        }
        // Track 15.1 follow-up — seed the new joiner with their
        // own coin balance. Without this the client sits at the
        // default PlayerStats.coins (0) and the vendor pre-flight
        // "you don't have enough coins" check fires for every
        // purchase. Buy/sell apply phases will keep the client
        // in sync after this seed.
        if let Some(new_conn) = connections.get(new_id) {
            handlers::send_coins_update(&mut *server, *new_id, new_conn.coins);
        }
        // Seed the new joiner with their own HP, mana and stamina. The regen
        // fan only sends a value that changed since its last send, and
        // `from_spawn` starts that baseline at the persisted values, so a
        // character who left dead with full mana and stamina was never sent
        // anything: the client kept the full bars `apply_character` gives it,
        // never learned it was dead, and never respawned, while the server
        // refused every move (2026-10-26). The same gap left a hurt character
        // with no HP regen (out of food) showing a full bar.
        if let Some(new_conn) = connections.get(new_id) {
            handlers::fan_out_resources(&mut *server, std::slice::from_ref(new_id), new_conn);
        }
        // The doors standing open; a joiner's client begins with every door
        // shut, or as it knew them before its link dropped.
        handlers::send_door_states(&mut *server, *new_id, terrain.obstacles().open_doors());
        // The shared sky: a joiner is told the hour at once instead of
        // waiting up to a minute for the next broadcast (step 7-ter).
        handlers::fan_out_time_of_day(
            &mut *server,
            std::slice::from_ref(new_id),
            clock::current_hour(),
        );
        // Seed the new joiner with their persisted XP into the current level.
        // ConnectOk carries level but not xp, so `apply_character` leaves the
        // client bar at 0/band until the first XpGained; without this seed a
        // relog reads "0/X" until the next kill snaps it up (playtest report).
        // amount = 0 sets the bar absolutely with NO combat line client-side
        // (`apply_remote_xp` only emits the "gained" line when amount > 0);
        // kill / quest XpGained keep it in sync after.
        if let Some(new_conn) = connections.get(new_id) {
            handlers::send_xp_gained(&mut *server, *new_id, 0, new_conn.xp, new_conn.xp_to_next);
        }
        // PD_W0015 — seed the new joiner with their bank balance so the
        // BankWindow shows the right total the moment they open it (the
        // client caches it; deposit/withdraw keep it in sync after).
        if let Some(new_conn) = connections.get(new_id) {
            handlers::send_bank_snapshot(&mut *server, *new_id, new_conn.bank_coins);
        }
        // PD_W0016 — seed both item vaults (personal + account-shared) so
        // the BankWindow's Items tab renders correctly on first open.
        if let Some(new_conn) = connections.get(new_id) {
            let personal = new_conn.bank_items.to_snapshot();
            let shared = new_conn.account_bank_items.to_snapshot();
            handlers::send_bank_item_snapshot(&mut *server, *new_id, false, personal);
            handlers::send_bank_item_snapshot(&mut *server, *new_id, true, shared);
        }
        // Track 18.1 — seed the new joiner with their three
        // passive skill score maps (weapon / armor / casting).
        // Without this the client autoloads sit at uninitialized
        // dicts and the character window renders zeros until the
        // first advance fires.
        if let Some(new_conn) = connections.get(new_id) {
            handlers::send_skill_progress_snapshot(&mut *server, *new_id, new_conn);
            // The server-held spell bar (audit fix 5): the client's bar
            // adopts it, or seeds it once if the server holds none yet.
            handlers::send_spell_gems(&mut *server, *new_id, new_conn);
        }
        // Factions and alignment (2026-10-23): every standing the
        // character has moved and the alignment score, so the client
        // follows the server's numbers from the first frame.
        if let Some(new_conn) = connections.get_mut(new_id) {
            handlers::send_factions_snapshot(&mut *server, *new_id, new_conn);
            handlers::send_alignment_if_due(&mut *server, *new_id, new_conn, true);
        }
        // PD_W0024 — seed the joiner's quest journal: every active quest
        // with its per-objective progress, plus the full completed set
        // (so the client greys out re-offers of finished quests). This is
        // what makes the journal survive relog and server restart.
        if let Some(new_conn) = connections.get(new_id) {
            let active: Vec<(String, Vec<i32>)> = new_conn
                .active_quests
                .iter()
                .map(|(id, p)| (id.clone(), p.clone()))
                .collect();
            let completed: Vec<String> = new_conn.completed_quests.iter().cloned().collect();
            handlers::send_quest_snapshot(&mut *server, *new_id, active, completed);
        }
        // Track 5 sub-task 1B — seed the new joiner with alive enemies
        // in their AOI neighbourhood. Track 7: filter by aoi.can_see
        // so only nearby enemies are seeded on enter-world.
        let joiner_cell = connections
            .get(new_id)
            .map(|c| c.aoi_cell)
            .unwrap_or((0, 0));
        for entity in enemies.values() {
            // Pets share this map and were seeded here as EnemySpawn on
            // top of their PetSpawn above; the client's enemy manager
            // has no partition guard, so a late joiner got a second,
            // enemy-flavoured node riding the pet's Positions.
            if !entity.is_alive() || entity.is_pet() {
                continue;
            }
            let enemy_cell = aoi::cell_for(entity.pos.x, entity.pos.z);
            if aoi.can_see(joiner_cell, enemy_cell) {
                handlers::fan_out_enemy_spawn(
                    &mut *server,
                    std::slice::from_ref(new_id),
                    entity,
                    None,
                );
            }
        }
        // Then the loot bags and the bodies in sight (so a relog near your
        // body, or a walk back to it, shows it), as many as there is room for.
        let joiner_pos = connections
            .get(new_id)
            .map(|c| c.aoi_pos())
            .unwrap_or(Vec3f::ZERO);
        let in_sight = aoi.entities_visible_from(joiner_cell);
        show_litter(
            &mut *server,
            *new_id,
            joiner_pos,
            in_sight,
            loot_bags,
            corpses,
        );
    }
}

pub(super) fn fan_out_events(
    world: &mut WorldState,
    q: &mut Intents,
    _now: Instant,
    in_world_recipients: &[ClientId],
) {
    let WorldState {
        server,
        connections,
        aoi,
        group_manager,
        ..
    } = world;
    let Intents {
        to_disconnect,
        cast_fanouts,
        combat_fanouts,
        death_fanouts,
        player_target_fanouts,
        chat_fanouts,
        inspect_intents,
        ..
    } = q;
    // 4b. (Track 6 removed the client-driven ResourceUpdate fan-out.
    //     Resources are now server-authoritative: regen mutates
    //     `conn.hp` / `conn.mp` / `conn.stamina` in step 4l below and
    //     fans `HealthUpdate` / `ManaUpdate` / `StaminaUpdate` to all
    //     in_world clients including the owner. Step 4a still uses
    //     `fan_out_resources` to seed new joiners with the current
    //     value.)
    // 4c. Cast lifecycle fan-out — owning client → every other in_world
    //     peer. Events processed in arrival order so CastStart precedes
    //     CastComplete from the same sender. Sender receives nothing
    //     back; they already know their own cast state.
    for (sender_id, event) in cast_fanouts.drain(..) {
        if to_disconnect.contains(&sender_id) {
            continue;
        }
        let Some(sender) = connections.get(&sender_id) else {
            continue;
        };
        let caster = sender.char_id as u64;
        let recipients: Vec<ClientId> = in_world_recipients
            .iter()
            .filter(|id| **id != sender_id)
            .copied()
            .collect();
        match event {
            CastEvent::Start {
                spell_name,
                duration,
            } => handlers::fan_out_cast_start(
                &mut *server,
                &recipients,
                caster,
                spell_name,
                duration,
            ),
            CastEvent::Complete { spell_name } => {
                handlers::fan_out_cast_complete(&mut *server, &recipients, caster, spell_name)
            }
            CastEvent::Fail { reason } => {
                handlers::fan_out_cast_fail(&mut *server, &recipients, caster, reason)
            }
        }
    }

    // 4e. Combat event fan-out (Hit / Miss / Evade). Same in_world
    //     recipient filter as the cast / buff paths. The target's
    //     own client also receives the broadcast — RemotePlayerManager
    //     filters target == own_id and routes through the
    //     incoming-damage UI path (different render from outgoing).
    for (sender_id, event) in combat_fanouts.drain(..) {
        if to_disconnect.contains(&sender_id) {
            continue;
        }
        let Some(sender) = connections.get(&sender_id) else {
            continue;
        };
        let attacker = sender.char_id as u64;
        let recipients: Vec<ClientId> = in_world_recipients
            .iter()
            .filter(|id| **id != sender_id)
            .copied()
            .collect();
        match event {
            CombatEvent::Hit {
                target,
                amount,
                crit,
                dmg_type,
            } => handlers::fan_out_hit(
                &mut *server,
                &recipients,
                attacker,
                target,
                amount,
                crit,
                dmg_type,
            ),
            CombatEvent::Miss { target } => {
                handlers::fan_out_miss(&mut *server, &recipients, attacker, target)
            }
            CombatEvent::Evade { target } => {
                handlers::fan_out_evade(&mut *server, &recipients, attacker, target)
            }
        }
    }

    // 4f. Death fan-out — EntityDied to in_world peers. Receiver
    //     RemotePlayer plays a fall-over animation in place; respawn
    //     is implied by the next ResourceUpdate (peer's HP coming
    //     back from 0 → non-zero stands them up). No separate Respawn
    //     variant by design (handoff Q3 option a).
    for sender_id in death_fanouts.iter() {
        if to_disconnect.contains(sender_id) {
            continue;
        }
        let Some(sender) = connections.get(sender_id) else {
            continue;
        };
        let entity_id = sender.char_id as u64;
        let recipients: Vec<ClientId> = in_world_recipients
            .iter()
            .filter(|id| *id != sender_id)
            .copied()
            .collect();
        handlers::fan_out_entity_died(&mut *server, &recipients, entity_id);
    }

    // Track 22.H: player target fan-out, for the target-of-target frame.
    // Only the LATEST target per sender per tick goes out (a burst of
    // retargets is one message, not one per player per retarget), and
    // only to players who can see the sender: nobody else has a frame
    // to draw it in, and a world-wide fan told everyone who was fighting
    // what. The sender and clients flagged for disconnect are skipped.
    let mut latest_target: HashMap<ClientId, Option<EntityId>> = HashMap::new();
    for (sender_id, target) in player_target_fanouts.drain(..) {
        latest_target.insert(sender_id, target);
    }
    for (sender_id, target) in latest_target {
        if to_disconnect.contains(&sender_id) {
            continue;
        }
        let Some(sender) = connections.get(&sender_id) else {
            continue;
        };
        let entity_id = sender.char_id as u64;
        let visible = aoi.entities_visible_from(sender.aoi_cell);
        let recipients: Vec<ClientId> = in_world_recipients
            .iter()
            .filter(|id| **id != sender_id && visible.contains(*id))
            .copied()
            .collect();
        handlers::fan_out_entity_target(&mut *server, &recipients, entity_id, target);
    }

    // Chat fan-out. Recipient set depends on channel:
    // - Say: everyone within SAY_RANGE of the sender, sender excluded.
    // - Shout / Ooc: every in-world client, sender excluded.
    // - Group: the sender's group, sender excluded.
    // - Tell: the one connection whose `name` matches `target_name`
    //   case-insensitively. If not found, fan a system message back
    //   to the sender so they know the tell didn't land.
    // - Other channels are ignored at this layer.
    for (sender_id, channel, text, speaker, target_name) in chat_fanouts.drain(..) {
        if to_disconnect.contains(&sender_id) {
            continue;
        }
        use protocol::world::ChatChannel;
        match channel {
            ChatChannel::Say => {
                let recipients = say_recipients(sender_id, connections);
                handlers::fan_out_chat_message(&mut *server, &recipients, &speaker, channel, &text);
            }
            ChatChannel::Shout | ChatChannel::Ooc => {
                let recipients: Vec<ClientId> = in_world_recipients
                    .iter()
                    .filter(|id| **id != sender_id)
                    .copied()
                    .collect();
                handlers::fan_out_chat_message(&mut *server, &recipients, &speaker, channel, &text);
            }
            ChatChannel::Group => {
                // Fan to every member of the sender's group (except
                // the sender themself, who added the local echo).
                let Some(group) = group_manager.group_of(sender_id) else {
                    continue; // sender isn't in a group
                };
                // Whoever had no room for it is named to the sender, who has
                // the line on their own screen and would think it was heard.
                let mut missed: Vec<&str> = Vec::new();
                for id in group.members.iter().filter(|id| **id != sender_id) {
                    let Some(mate) = connections.get(id).filter(|c| c.in_world) else {
                        continue;
                    };
                    let to = std::slice::from_ref(id);
                    if !handlers::fan_out_chat_message(server, to, &speaker, channel, &text) {
                        missed.push(&mate.name);
                    }
                }
                if !missed.is_empty() {
                    handlers::send_system_line(&mut *server, sender_id, &not_heard(&missed));
                }
            }
            ChatChannel::Tell => {
                let Some(target) = target_name.as_deref() else {
                    continue;
                };
                let target_lower = target.to_lowercase();
                let recipient_id = connections
                    .iter()
                    .find(|(_, c)| c.in_world && c.name.to_lowercase() == target_lower)
                    .map(|(id, _)| *id);
                // Bounced: the sender is told that nobody of that name is
                // online, or that the one who is was not sent it. On the System
                // channel, so the client can colour it unlike a real tell.
                let bounce = match recipient_id {
                    None => format!("{target} is not currently playing."),
                    Some(rid) => {
                        let to = [rid];
                        if handlers::fan_out_chat_message(server, &to, &speaker, channel, &text) {
                            continue;
                        }
                        not_heard(&[target])
                    }
                };
                handlers::send_system_line(&mut *server, sender_id, &bounce);
            }
            _ => {}
        }
    }

    // Inspect-player drain. Look up target by char_id, ensure they're
    // in-world and within INSPECT_RANGE, pack their paperdoll slot map
    // into `(slot, item_path)` pairs and send back to the inspector only.
    // Empty result for unknown / offline targets — client renders "—"
    // everywhere.
    for (inspector_id, target_char_id) in inspect_intents.drain(..) {
        if to_disconnect.contains(&inspector_id) {
            continue;
        }
        let Some(inspector_pos) = connections.get(&inspector_id).map(|c| c.pos) else {
            continue;
        };
        // Range gate (exploit audit finding 10): a paperdoll used to be
        // readable from anywhere in the world. Written as "keep only
        // when dist <= RANGE" so a non-finite distance refuses instead of
        // slipping past a `dist > RANGE` test (the NaN Move lesson).
        //
        // A target that is too far, offline, or an id that never existed
        // all get the SAME answer: one generic line and an empty result.
        // Naming the target in the refusal, or answering "far" and
        // "absent" differently, would turn the gate into a char_id to
        // name map and an is-online oracle for anyone enumerating ids.
        let target = connections
            .iter()
            .find(|(_, c)| c.char_id == target_char_id && c.in_world)
            .filter(|(_, c)| inspector_pos.distance_to(c.pos) <= INSPECT_RANGE);
        if target.is_none() {
            handlers::send_refusal(
                &mut *server,
                inspector_id,
                "That player is not close enough to inspect.",
            );
        }
        let (target_name, slots) = match target {
            Some((_, c)) => {
                let mut slots: Vec<(u8, String)> = c
                    .inventory
                    .equipment
                    .iter()
                    .map(|(slot, entry)| (*slot, entry.item_path.clone()))
                    .collect();
                slots.sort_by_key(|(slot, _)| *slot);
                (c.name.clone(), slots)
            }
            None => (String::new(), Vec::new()),
        };
        handlers::send_inspect_result(
            &mut *server,
            inspector_id,
            target_char_id,
            target_name,
            slots,
        );
    }
}

/// What somebody is told whose words those of these `names` had no room for.
fn not_heard(names: &[&str]) -> String {
    let names = names.join(" and ");
    format!("{names} did not hear that. Try again in a moment.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::corpses::Corpse;
    use crate::world::loot::LootItemStack;
    use protocol::world::{Coins, ServerWorldMsg};

    /// What a player had no room to be shown is told once their channel has
    /// emptied, as it stands then: the bars, targets and effects of whoever is
    /// in view, a group-mate's and their own pet's wherever they are, the
    /// roster, and the bags. Until 2026-12-31 all of it was sent whatever the
    /// room was and cut them off; left out and not told again, a bar would show
    /// the health of a fight long over.
    #[test]
    fn what_there_was_no_room_for_is_shown_again() {
        const VIEWER: ClientId = 7;
        const PEER: ClientId = 8;
        const MATE: ClientId = 9;
        const STRANGER: ClientId = 10;
        let start = Instant::now();
        let at = |metres: f32| Vec3f {
            x: metres,
            y: 0.0,
            z: 0.0,
        };
        let mut server = RenetServer::new(crate::world::connection_config());
        let mut client = server.new_local_client(VIEWER);
        let mut aoi = AoiGrid::new();
        let mut connections: HashMap<ClientId, PerConnection> = HashMap::new();
        // The peer stands beside the viewer; the mate and the stranger are
        // two kilometres off.
        for (id, off) in [
            (VIEWER, 0.0),
            (PEER, 3.0),
            (MATE, 2_000.0),
            (STRANGER, 2_000.0),
        ] {
            let mut spawn = crate::world::fuzzing::spawn();
            spawn.char_id = id as i64;
            let mut conn = PerConnection::from_spawn(spawn, start);
            conn.in_world = true;
            conn.pos = at(off);
            conn.aoi_cell = aoi::cell_for(off, 0.0);
            conn.current_target = Some(id + 100);
            aoi.insert(id, conn.aoi_cell);
            connections.insert(id, conn);
        }
        let mut groups = GroupManager::new();
        groups.record_invite(VIEWER, MATE);
        assert!(groups.accept(MATE, VIEWER).is_some());
        let mut enemies: HashMap<EntityId, Entity> = HashMap::new();
        let mut put = |off: f32, owner: Option<EntityId>, hp: f32| {
            let template = pet_templates::lookup("skeleton").expect("a skeleton");
            let mut e = Entity::from_spawn(0, at(off), template, start);
            if owner.is_some() {
                e.id = entity::mint_pet_id();
                e.owner = owner;
            }
            e.hp = hp;
            e.target = Some(PEER);
            aoi.insert(e.id, aoi::cell_for(off, 0.0));
            let id = e.id;
            enemies.insert(id, e);
            id
        };
        let near = put(5.0, None, 3.0);
        let far = put(2_000.0, None, 4.0);
        let own = put(2_000.0, Some(VIEWER), 5.0);
        let loaf = LootItemStack {
            item_path: "res://data/loot/items/bread_loaf.tres".into(),
            count: 1,
            equip_slot: None,
        };
        let bag = LootBag::new(at(2.0), vec![loaf], Coins::ZERO, String::new(), None, start);
        aoi.insert(bag.id, aoi::cell_for(2.0, 0.0));
        let bag_id = bag.id;
        let bags = HashMap::from([(bag.id, bag)]);
        let corpses = HashMap::new();

        let mut end_of_tick = |server: &mut RenetServer, secs: f32| {
            let now = start + Duration::from_secs_f32(secs);
            show_those_who_caught_up(
                server,
                &mut connections,
                &aoi,
                &enemies,
                &bags,
                &corpses,
                &groups,
                now,
            );
        };
        let free = |s: &RenetServer| s.channel_available_memory(VIEWER, CHANNEL_SYSTEM);
        // More than half of the channel under way.
        let fill = |s: &mut RenetServer| s.send_message(VIEWER, CHANNEL_SYSTEM, vec![0; 40_000]);
        // Everything that has come, read; and it is acknowledged.
        let mut arrive = |server: &mut RenetServer| {
            let mut told = Vec::new();
            for _ in 0..2 {
                server
                    .process_local_client(VIEWER, &mut client)
                    .expect("the viewer's client");
                while let Some(bytes) = client.receive_message(CHANNEL_SYSTEM) {
                    let cfg = bincode::config::standard();
                    if bytes.len() < 40_000 {
                        let (msg, _): (ServerWorldMsg, _) =
                            bincode::serde::decode_from_slice(&bytes, cfg).expect("ours");
                        told.push(msg);
                    }
                }
            }
            told
        };

        // Nobody has missed anything, and nobody is told anything.
        let whole = free(&server);
        end_of_tick(&mut server, 0.0);
        assert_eq!(free(&server), whole);
        // Half of it under way: whatever was left out has to wait for room.
        fill(&mut server);
        let left = free(&server);
        end_of_tick(&mut server, 1.0);
        assert_eq!(free(&server), left, "not while there is none");
        assert!(arrive(&mut server).is_empty());
        end_of_tick(&mut server, 1.9);
        assert!(arrive(&mut server).is_empty(), "nor on the heels of it");
        end_of_tick(&mut server, 2.0);
        let told = arrive(&mut server);

        let bar = |who: u64| {
            told.iter().find_map(|m| match m {
                ServerWorldMsg::HealthUpdate { id, hp, .. } if *id == who => Some(*hp),
                _ => None,
            })
        };
        let whole_hp = crate::world::fuzzing::spawn().hp;
        assert_eq!(bar(PEER), Some(whole_hp), "whoever is in view");
        assert_eq!(bar(MATE), Some(whole_hp), "a group-mate, wherever they are");
        assert_eq!(bar(STRANGER), None, "nobody else's");
        assert_eq!(
            (bar(near), bar(far), bar(own)),
            (Some(3.0), None, Some(5.0))
        );
        let targets: HashMap<EntityId, Option<EntityId>> = told
            .iter()
            .filter_map(|m| match m {
                ServerWorldMsg::EntityTarget { id, target } => Some((*id, *target)),
                _ => None,
            })
            .collect();
        let wanted = [
            (PEER, Some(PEER + 100)),
            (MATE, Some(MATE + 100)),
            (near, Some(PEER)),
            (own, Some(PEER)),
        ];
        assert_eq!(targets, HashMap::from(wanted));
        let effects = |who: u64| {
            let of = |m: &&ServerWorldMsg| matches!(m, ServerWorldMsg::BuffSnapshot { target, .. } if *target == who);
            told.iter().filter(of).count()
        };
        assert_eq!([PEER, MATE, near, own].map(effects), [1; 4]);
        assert_eq!([STRANGER, far].map(effects), [0; 2]);
        let has = |what: &dyn Fn(&ServerWorldMsg) -> bool| told.iter().filter(|m| what(m)).count();
        assert_eq!(
            has(&|m| matches!(m, ServerWorldMsg::LootBagSpawn { bag_id: id, .. } if *id == bag_id)),
            1
        );
        assert_eq!(
            has(
                &|m| matches!(m, ServerWorldMsg::GroupRoster { members, .. } if members.len() == 2)
            ),
            1
        );

        // Once, and for somebody who falls behind again at once, not at once.
        end_of_tick(&mut server, 2.1);
        assert!(arrive(&mut server).is_empty(), "told once");
        fill(&mut server);
        end_of_tick(&mut server, 3.0);
        arrive(&mut server);
        end_of_tick(&mut server, 6.9);
        assert!(arrive(&mut server).is_empty(), "five seconds between them");
        end_of_tick(&mut server, 7.0);
        assert_eq!(arrive(&mut server).len(), told.len(), "and then all of it");
    }

    /// Beside a heap that fills their share of the channel, with a word lost just
    /// before it was shown: what comes after is held back in the player's own
    /// program until that word has been sent again, and it holds no more than
    /// the channel does. Shown everything again as soon as the first showing was
    /// acknowledged, it held two of them and gave the connection up.
    ///
    /// And shown again they are short of nothing: once is the end of it, however
    /// long they stay, and however far off they are.
    #[test]
    fn nobody_is_shown_a_heap_twice_behind_one_lost_word() {
        for ticks_away in [0, 2] {
            beside_a_heap(ticks_away);
        }
    }

    /// ...with everything `ticks_away` on the way, each way.
    fn beside_a_heap(ticks_away: u32) {
        const VIEWER: ClientId = 7;
        const TICK: Duration = Duration::from_millis(50);
        let start = Instant::now();
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), start);
        (conn.in_world, conn.pos) = (true, Vec3f::ZERO);
        conn.aoi_cell = aoi::cell_for(0.0, 0.0);
        let mut aoi = AoiGrid::new();
        aoi.insert(VIEWER, conn.aoi_cell);
        let mut connections = HashMap::from([(VIEWER, conn)]);
        let mut bags = HashMap::new();
        for _ in 0..1_000 {
            let loaf = LootItemStack {
                item_path: "res://data/loot/items/bread_loaf.tres".into(),
                count: 1,
                equip_slot: None,
            };
            let bag = LootBag::new(
                Vec3f::ZERO,
                vec![loaf],
                Coins::ZERO,
                String::new(),
                None,
                start,
            );
            aoi.insert(bag.id, aoi::cell_for(0.0, 0.0));
            bags.insert(bag.id, bag);
        }
        let (enemies, corpses, groups) = (HashMap::new(), HashMap::new(), GroupManager::new());

        let config = crate::world::connection_config;
        let mut server = RenetServer::new(config());
        server.add_connection(VIEWER);
        let mut client = renet::RenetClient::new(config());
        client.set_connected();
        let mut shown = Vec::new();
        let mut on_the_way = std::collections::VecDeque::new();
        let mut on_the_way_back = std::collections::VecDeque::new();
        for tick in 0..400u32 {
            server.update(TICK);
            client.update(TICK);
            on_the_way_back.push_back(client.get_packets_to_send());
            if on_the_way_back.len() > ticks_away as usize {
                for packet in on_the_way_back.pop_front().expect("one of them") {
                    server.process_packet_from(&packet, VIEWER).expect("here");
                }
            }
            match tick {
                0 => handlers::send_system_line(&mut server, VIEWER, "A word."),
                1 => show_litter(
                    &mut server,
                    VIEWER,
                    Vec3f::ZERO,
                    aoi.entities_visible_from((0, 0)),
                    &bags,
                    &corpses,
                ),
                _ => {}
            }
            let now = start + TICK * tick;
            show_those_who_caught_up(
                &mut server,
                &mut connections,
                &aoi,
                &enemies,
                &bags,
                &corpses,
                &groups,
                now,
            );
            let sent = server.get_packets_to_send(VIEWER).expect("here");
            on_the_way.push_back(if tick > 0 { sent } else { Vec::new() });
            if on_the_way.len() > ticks_away as usize {
                for packet in on_the_way.pop_front().expect("one of them") {
                    client.process_packet(&packet);
                }
            }
            assert!(
                client.is_connected(),
                "tick {tick}: {:?}",
                client.disconnect_reason()
            );
            while client.receive_message(CHANNEL_SYSTEM).is_some() {
                shown.push(tick);
            }
        }
        let count = |from, to| shown.iter().filter(|t| (from..to).contains(*t)).count();
        let there = 3 + ticks_away;
        assert_eq!(
            count(0, there),
            0,
            "held back behind the word that was lost"
        );
        assert!(count(there, there + 7) > 300, "the heap, once it had come");
        let again = count(there + 7, 60);
        assert!(again > 100, "the nearest once more, when that had settled");
        assert_eq!(
            count(60, 400),
            0,
            "and that is all they had missed ({ticks_away} away)"
        );
    }

    /// Who has just taken something from a bag sees what is left in it whatever
    /// room they have, and whoever else is at it while they have much at all:
    /// each names what they take next by its row.
    #[test]
    fn whoever_is_at_a_bag_sees_what_is_left() {
        const TAKER: ClientId = 7;
        const BESIDE: ClientId = 8;
        const OTHER: ClientId = 9;
        const ALL: [ClientId; 3] = [TAKER, BESIDE, OTHER];
        let mut server = RenetServer::new(crate::world::connection_config());
        for id in ALL {
            server.add_connection(id);
            server.send_message(id, CHANNEL_SYSTEM, vec![0; 40_000]);
        }
        let free = |s: &RenetServer| ALL.map(|id| s.channel_available_memory(id, CHANNEL_SYSTEM));
        let [before, ..] = free(&server);
        let bag = LootBag::new(
            Vec3f::ZERO,
            Vec::new(),
            Coins::ZERO,
            String::new(),
            None,
            Instant::now(),
        );
        show_bag(&mut server, &ALL, &bag);
        assert_eq!(free(&server), [before; 3]);
        // The taker has walked on since; the last of them stands further off
        // than anybody can take from.
        let connections: HashMap<ClientId, PerConnection> = ALL
            .into_iter()
            .zip([50.0, LOOT_PICKUP_RANGE - 0.1, LOOT_PICKUP_RANGE + 0.1])
            .map(|(id, x)| {
                let mut conn =
                    PerConnection::from_spawn(crate::world::fuzzing::spawn(), Instant::now());
                conn.pos = Vec3f { x, ..Vec3f::ZERO };
                (id, conn)
            })
            .collect();
        let left = |s: &mut RenetServer| show_what_is_left(s, &connections, &ALL, &[TAKER], &bag);
        left(&mut server);
        let [taker, beside, other] = free(&server);
        assert!(taker < before && beside < before);
        assert_eq!(other, before);
        for id in ALL {
            server.send_message(id, CHANNEL_SYSTEM, vec![0; 10_000]);
        }
        let [taker, beside, _] = free(&server);
        left(&mut server);
        assert!(free(&server)[0] < taker, "whatever room there is");
        assert_eq!(free(&server)[1], beside);
    }

    /// A group is spoken to by itself, and who of it did not hear is named.
    #[test]
    fn who_did_not_hear_is_named() {
        let line = "Bob did not hear that. Try again in a moment.";
        assert_eq!(not_heard(&["Bob"]), line);
        assert!(not_heard(&["Bob", "Mira"]).starts_with("Bob and Mira did not hear that."));
    }

    /// A heap of bodies and bags cuts nobody off. A message past the reliable
    /// channel's 64 KB ends the connection, and whoever logged in beside a
    /// heap was sent all of it at once: some fourteen hundred bodies, which one
    /// client could leave in the square in an evening, and nobody arrived there
    /// any more (found by a review, 2026-12-30). Now a player is shown their
    /// own body first, with what is on it, then other people's, then the
    /// nearest bags, and stays connected with half the channel free; and what
    /// goes out of sight is told while the channel is that full.
    #[test]
    fn a_heap_of_bodies_and_bags_cuts_nobody_off() {
        const WALKER: ClientId = 7;
        let now = Instant::now();
        let mut server = RenetServer::new(crate::world::connection_config());
        let mut client = server.new_local_client(WALKER);
        let at = |metres: f32| Vec3f {
            x: metres,
            y: 0.0,
            z: 0.0,
        };
        let loaf = || LootItemStack {
            item_path: "res://data/loot/items/bread_loaf.tres".into(),
            count: 1,
            equip_slot: None,
        };
        let mut aoi = AoiGrid::new();
        let mut corpses = HashMap::new();
        let mut loot_bags = HashMap::new();
        let mut lay = |aoi: &mut AoiGrid, id: EntityId, owner: i64, pos: Vec3f| {
            let name = "Aboutfourandtwentyletter".to_string();
            let stacks = vec![loaf()];
            let body = Corpse::new(
                id,
                owner,
                owner,
                name,
                String::new(),
                pos,
                stacks,
                Coins::ZERO,
                0,
                false,
                now,
            );
            aoi.insert(id, aoi::cell_for(pos.x, pos.z));
            corpses.insert(id, body);
        };
        // Two thousand bags from the walker's feet outward, a hundred of other
        // people's bodies beyond them, and its own body the furthest off. (No
        // bag comes near the bodies' ids: they are minted from the base up.)
        let first = protocol::world::LOOT_BAG_ID_BASE + 1_000_000;
        lay(&mut aoi, first, WALKER as i64, at(100.0));
        for n in 1..=100 {
            lay(&mut aoi, first + n, 8, at(60.0 + n as f32 * 0.1));
        }
        lay(&mut aoi, first + 500, 8, at(5_000.0));
        let mut bags: Vec<EntityId> = Vec::new();
        for n in 0..2_000 {
            let pos = at(n as f32 * 0.02);
            let bag = LootBag::new(pos, vec![loaf()], Coins::ZERO, String::new(), None, now);
            aoi.insert(bag.id, aoi::cell_for(pos.x, pos.z));
            bags.push(bag.id);
            loot_bags.insert(bag.id, bag);
        }

        let in_sight = aoi.entities_visible_from(aoi::cell_for(0.0, 0.0));
        let ids = || in_sight.iter().copied();
        let order = litter_in_order(WALKER, at(0.0), ids(), &loot_bags, &corpses);
        let mut wanted = vec![first];
        wanted.extend((1..=100).map(|n| first + n));
        wanted.extend(&bags);
        assert_eq!(
            order, wanted,
            "its own, then bodies, then bags, all but the one out of sight"
        );

        show_litter(&mut server, WALKER, at(0.0), ids(), &loot_bags, &corpses);
        assert!(server.is_connected(WALKER), "the heap cut the walker off");
        let free = server.channel_available_memory(WALKER, crate::world::CHANNEL_SYSTEM);
        assert!(
            (LITTER_ROOM - 1_024..LITTER_ROOM + 1_024).contains(&free),
            "half the channel is left for everything else: {free}"
        );
        // Straight on and out of sight of all of it, with nothing of that
        // acknowledged yet: each of them is told to be gone.
        for id in ids() {
            hide_litter(&mut server, WALKER, id);
        }

        server
            .process_local_client(WALKER, &mut client)
            .expect("the walker's client");
        let mut shown: Vec<EntityId> = Vec::new();
        let (mut contents, mut others, mut gone) = (0, 0, 0);
        while let Some(bytes) = client.receive_message(crate::world::CHANNEL_SYSTEM) {
            let (msg, _) = bincode::serde::decode_from_slice::<ServerWorldMsg, _>(
                &bytes,
                bincode::config::standard(),
            )
            .expect("a message of ours");
            match msg {
                ServerWorldMsg::CorpseSpawn { corpse_id, .. } => {
                    others += usize::from(corpse_id != first);
                    shown.push(corpse_id);
                }
                ServerWorldMsg::LootBagSpawn { bag_id, .. } => shown.push(bag_id),
                ServerWorldMsg::CorpseContents { corpse_id, .. } => {
                    assert_eq!(corpse_id, first, "nobody is told what is on another's body");
                    contents += 1;
                }
                ServerWorldMsg::EntityDespawn { .. } => gone += 1,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(contents, 1, "what is on its own, so that it can be looted");
        assert_eq!(others, 100, "no bag hides a body");
        assert!(
            shown.len() > 300 && shown.len() < 1_500,
            "as many as there is room for: {}",
            shown.len()
        );
        assert_eq!(shown[..], order[..shown.len()], "in that order");
        assert_eq!(gone, order.len(), "no picture of a thing is left behind");

        // Walking away from a heap ten times as deep.
        for n in 0..20_000 {
            hide_litter(&mut server, WALKER, first + n);
        }
        assert!(server.is_connected(WALKER), "leaving it cut the walker off");
    }
}
