//! World UDP service — renet 2.0 over Secure-mode netcode.
//!
//! Architecture: one `RenetServer` + `NetcodeServerTransport` driven by a
//! 20 Hz tick task. Per-connection state lives in [`connection::PerConnection`]
//! inside [`tick::WorldState`]; the tick loop owns it exclusively, so no
//! locking. Persistence runs inline (every 60 s) — for one player a
//! ~1 ms SQLite write inside the tick is acceptable; refactor when the
//! population grows.
//!
//! Auth handoff: the launcher hits `RequestWorldToken` over the auth WS;
//! the auth handler validates the session and char ownership, then calls
//! [`mint_connect_token`] to produce a renet `ConnectToken` signed with
//! the shared `netcode_private_key`. The launcher delivers those bytes to
//! the game .exe (track D will define the temp-file handoff).

mod active_skills;
pub mod alignment;
mod aoi;
mod buffs;
mod cast_gate;
mod clock;
mod combat;
mod connection;
mod corpses;
pub mod decks;
pub mod doors;
pub mod encumbrance;
mod entity;
pub mod factions;
pub mod fall;
pub mod flight_map;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzzing;
mod groups;
mod handlers;
mod health;
pub mod hunger;
mod inventory;
mod items;
pub mod ledger;
mod loot;
mod named;
pub mod npcs;
pub mod obstacles;
#[cfg(test)]
mod obstacles_content;
mod persistence;
mod pet_templates;
mod progression;
mod quests;
mod regen;
pub mod roam;
pub mod roam_map;
#[cfg(test)]
mod rooms_content;
mod safe_areas;
mod songs;
// `pub` so the persistence layer (`crate::db::load_character`) can read MAX_LEVEL
// to clamp a stored level into the cap on load.
pub mod skills;
mod spawn_points;
mod spell_gems;
mod spell_power;
mod spells;
pub mod starter_kit;
pub mod terrain;
#[cfg(test)]
mod terrain_content;
mod tick;
mod trade;
pub mod vehicles;
pub mod water;
mod zones;

use crate::Config;
use anyhow::Context;
use protocol::world::WORLD_PROTOCOL_ID;
use renet::{ChannelConfig, ConnectionConfig, RenetServer, SendType};
use renet_netcode::{ConnectToken, NetcodeServerTransport, ServerAuthentication, ServerConfig};
use sqlx::SqlitePool;
use std::{
    collections::HashMap,
    net::{SocketAddr, ToSocketAddrs, UdpSocket},
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};
use tokio::task::JoinHandle;

/// Parses one of the data files compiled into the server (`include_str!`).
/// A parse failure is a bug in the shipped data, not a runtime condition, so
/// it stops the boot (or the first test that reads the table) rather than run
/// a world with half its data: each table's unit tests parse it, so CI meets
/// a broken file before any server does. This is the one panic live code
/// keeps on purpose under the `expect_used` rule: it is spelled `panic!` only
/// because `expect` cannot put the file's name in the message.
pub(crate) fn parse_embedded<T: serde::de::DeserializeOwned>(file: &str, text: &str) -> T {
    toml::from_str(text).unwrap_or_else(|e| panic!("{file} must parse; fix the embedded file: {e}"))
}

/// 20 Hz simulation tick.
pub const TICK_DT: Duration = Duration::from_millis(50);
/// Cap on simultaneous world connections. Pre-Steam alpha is friends-tier;
/// 64 covers any realistic load and lets renet pre-allocate slot buffers.
pub const MAX_CLIENTS: usize = 64;
/// Application-layer heartbeat timeout. renet's transport layer has its
/// own keepalive; this catches clients that stop sending app messages
/// (frozen game window) without the transport noticing.
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the address watch re-resolves `PROJECTDAWN_WORLD_ENDPOINT` when
/// it is a name (a DDNS name on the public host, whose home IP can change).
/// Five minutes is the DDNS updater's own cadence; a tighter watch would only
/// find the old address again.
pub const ADDRESS_WATCH_INTERVAL: Duration = Duration::from_secs(300);

// ── The advertised world address ──────────────────────────────────────────
// `PROJECTDAWN_WORLD_ENDPOINT` names where clients aim their UDP: `ip:port`,
// or on the public host `host:port` (a DDNS name). renet's netcode takes its
// public address ONCE, at construction, and refuses a connect token naming
// any other, so the name is resolved at boot and that address is what both
// the transport and every token carry. If the name later moves (the home IP
// changed), the address watch asks the world loop to checkpoint everyone and
// exit; systemd restarts the process on the new address, and the ~minute of
// reconnecting is the whole cost. The tokens never chase DNS on their own:
// one that named a new address while the old transport still ran would be
// refused for everyone.

/// Every address the advertised endpoint resolves to (one, for a literal).
pub fn resolve_world_endpoint_all(endpoint: &str) -> anyhow::Result<Vec<SocketAddr>> {
    if let Ok(addr) = endpoint.parse::<SocketAddr>() {
        return Ok(vec![addr]);
    }
    let addrs: Vec<SocketAddr> = endpoint
        .to_socket_addrs()
        .with_context(|| {
            format!("world_endpoint '{endpoint}' is neither ip:port nor a resolvable host:port")
        })?
        .collect();
    if addrs.is_empty() {
        anyhow::bail!("world_endpoint '{endpoint}' resolved to no address");
    }
    Ok(addrs)
}

/// Resolve the advertised endpoint to the one address clients are told. A
/// name with several addresses resolves to its first IPv4 one: the public
/// host's port forward is IPv4, and a token naming an IPv6 address the
/// router does not forward would fail for exactly the players whose DNS
/// returns IPv6 first.
pub fn resolve_world_endpoint(endpoint: &str) -> anyhow::Result<SocketAddr> {
    let addrs = resolve_world_endpoint_all(endpoint)?;
    addrs
        .iter()
        .copied()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first().copied())
        .ok_or_else(|| anyhow::anyhow!("world_endpoint '{endpoint}' resolved to no address"))
}

/// Resolve `endpoint` and record the result as the address every connect
/// token for it names. `main` calls it before either service starts; the
/// world calls it again at bind and gets the recorded address back.
pub fn register_world_endpoint(endpoint: &str) -> anyhow::Result<SocketAddr> {
    // A poisoned lock still holds the map of addresses; recover it rather
    // than refuse every connect token over one panic elsewhere.
    let mut map = boot_addrs().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(addr) = map.get(endpoint) {
        return Ok(*addr);
    }
    let addr = resolve_world_endpoint(endpoint)?;
    map.insert(endpoint.to_string(), addr);
    Ok(addr)
}

/// The address each running world was built with, by its endpoint string
/// (several worlds share a test process, each on its own port).
static BOOT_ADDRS: OnceLock<Mutex<HashMap<String, SocketAddr>>> = OnceLock::new();

fn boot_addrs() -> &'static Mutex<HashMap<String, SocketAddr>> {
    BOOT_ADDRS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The address a connect token for `endpoint` must name: the running world's
/// boot address, or, when no world in this process serves that endpoint (the
/// auth-only tests), a fresh resolve.
pub fn world_public_addr(endpoint: &str) -> anyhow::Result<SocketAddr> {
    if let Some(addr) = boot_addrs()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(endpoint)
    {
        return Ok(*addr);
    }
    resolve_world_endpoint(endpoint)
}

/// What the stop channel carries: whether the world loop is being asked to
/// end, and why. The loop reads it at the top of every tick (`tick::run`
/// step 0) and ends cleanly on anything but `Run`: everyone saved, everyone
/// told with the line that is true for them, every connection closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stop {
    /// Keep running.
    #[default]
    Run,
    /// A stop signal (SIGTERM from systemd, Ctrl-C): a clean exit.
    Signal,
    /// The advertised world name no longer resolves to the address the
    /// transport was built with (the address watch): the same clean stop,
    /// then an error exit so systemd (`Restart=on-failure`) brings the
    /// process back on the new address.
    AddressChanged,
}

/// What every player is told when the address watch restarts the server.
pub const RESTART_FOR_ADDRESS_CHANGE: &str =
    "The server's network address changed. Restarting now; your character is saved. Log back in in about a minute.";

/// Re-resolve `endpoint` every `ADDRESS_WATCH_INTERVAL` and ask for a restart
/// (`Stop::AddressChanged` on the stop channel) the first time it stops
/// resolving to `boot`. A failed lookup keeps the boot address (the name may
/// be briefly unavailable; the transport is not). `main` spawns it when the
/// endpoint is a name; the world loop itself never watches.
pub async fn address_watch(
    endpoint: String,
    boot: SocketAddr,
    stop: tokio::sync::watch::Sender<Stop>,
) {
    loop {
        tokio::time::sleep(ADDRESS_WATCH_INTERVAL).await;
        let name = endpoint.clone();
        // DNS blocks; keep it off the runtime's worker threads.
        // The boot address merely has to remain among the name's addresses: a
        // resolver that reorders two A records is not a move.
        match tokio::task::spawn_blocking(move || resolve_world_endpoint_all(&name)).await {
            Ok(Ok(addrs)) if !addrs.contains(&boot) => {
                tracing::warn!(
                    %boot,
                    now = ?addrs,
                    "world address changed — restarting so connect tokens name the new address"
                );
                let _ = stop.send(Stop::AddressChanged);
                return;
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "address watch: resolve failed; keeping the boot address")
            }
            Err(e) => tracing::warn!(error = %e, "address watch: resolver task failed"),
        }
    }
}
/// How long an UNCLEAN disconnect (crash, killed client, network drop)
/// leaves the character lingering in the world before it reaps. The body
/// stays targetable and killable for this window (the EverQuest "linkdead"
/// model) and a same-account relogin is refused until it elapses. A clean
/// Quit or a completed `/camp` reaps immediately instead. Tunable; see
/// docs/design/camp_and_linkdead.md.
pub const LINKDEAD_SECS: Duration = Duration::from_secs(30);
/// How long a voluntary `/camp` countdown runs before the player is logged
/// out cleanly. The player must be seated to start and the camp is cancelled
/// if they stand/move or take damage. Tunable; the voluntary mirror of
/// `LINKDEAD_SECS`. See docs/design/camp_and_linkdead.md.
pub const CAMP_SECS: Duration = Duration::from_secs(30);
/// Periodic position checkpoint cadence. Inventory/quest mutations write
/// per-mutation; this is just for "where was I when the power went out".
pub const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(60);
/// How often the world loop asks the database which accounts are banned, to
/// remove a banned account's character that is ALREADY in the world (login,
/// session use and world connect refuse a banned account on their own). One
/// small query per interval, skipped while nobody is connected; it is also
/// the longest a ban takes to reach a live session.
pub const BAN_SWEEP_INTERVAL: Duration = Duration::from_secs(10);
/// How long a kicked connection is left up after its Kick message is queued,
/// so the reliable message reaches the client before the transport drops (a
/// disconnect in the same tick would evict it and the player would see only a
/// generic connection loss). The server drops the connection itself after
/// this, so a client that ignores the kick gains one second.
pub const KICK_FLUSH_GRACE: Duration = Duration::from_secs(1);
/// Longest an enemy or pet goes without a Position fan-out while standing
/// still. Positions fan on change (the entity moved or turned since its last
/// send); this keepalive covers a dropped unreliable packet and bounds how
/// stale a client's view can get. Same value as `regen::MAX_BROADCAST_GAP`
/// (the resource fan-out's keepalive) but its own knob: an idle camp's whole
/// Position stream is one send per mob per visible player per this interval,
/// where it used to be one per 20 Hz tick.
pub const ENEMY_POSITION_KEEPALIVE: Duration = Duration::from_millis(500);
/// Cadence of the `enemy position fan` log line (sends in the window, alive
/// enemies, players in world) that measures the stream above. Skipped while
/// nobody is in world. The `world health` line (tick and checkpoint times
/// and the slope refusals, `health.rs`) shares the cadence, and is logged
/// with nobody in world only when a tick ran past its budget or a step was
/// refused.
pub const ENEMY_FAN_REPORT_INTERVAL: Duration = Duration::from_secs(60);
/// Where a character with no bind point respawns, and where a freshly created
/// character starts (`create_character` leaves `pos_*` NULL, which loads as
/// this point, and binds it here). Keeping the fallback identical to the
/// new-character spawn means an unbound player always wakes up somewhere
/// known-safe rather than beside whatever just killed them. It is the middle
/// of Coldrun's market square, the harbour town under the Anvil, on the
/// market's terrace. LOCKSTEP with the client's
/// `ZoneLayout.COLDRUN_ARRIVAL` (map x, map y = -world z) and
/// `COLDRUN_ARRIVAL_LEVEL`.
pub const STARTER_SPAWN: connection::Vec3f = connection::Vec3f {
    x: -822.0,
    y: ARRIVAL_LEVEL,
    z: 739.0,
};
/// The height of Coldrun's market terrace, where the starter spawn stands.
pub const ARRIVAL_LEVEL: f32 = 8.0;
/// A player's unbuffed running speed (m/s), the client's `player.gd` SPEED.
/// The server decides how fast a player moves: this, times the speed buffs
/// the server itself applied, times snare, times encumbrance. A Move's
/// direction says only which way and how much of a run (its length is
/// clamped to 1; a crouch sends a half-length one), never how fast: it used
/// to carry the client's own speed against a 7.5 m/s ceiling, so a modified
/// client ran 1.5x and an honest one under Spirit of Wolf got the buff twice.
pub const RUN_SPEED: f32 = 5.0;
/// The slowest a snare leaves a body: a tenth of its pace, so a snared player
/// can still inch along. A lockstep pair with the client's
/// `BuffManager.SNARE_SPEED_FLOOR`, which predicts the same pace.
pub const SNARE_SPEED_FLOOR: f32 = 0.1;
/// GM flight (docs/design/handoff_gm_flight.md): the speed `/fly` with no
/// number gives, m/s. Each of these five is a lockstep pair with `player.gd`
/// (`tools/check_constant_lockstep.gd`).
pub const DEFAULT_FLY_SPEED: f32 = 25.0;
/// The slowest and fastest speed `fly <m/s>` accepts; anything else (or a
/// number that is not finite) is dropped before the audit row.
pub const MIN_FLY_SPEED: f32 = 1.0;
pub const MAX_FLY_SPEED: f32 = 100.0;
/// How much longer than 1 a flier's Move direction may be: the client sends
/// its boost (Ctrl, Minecraft's sprint) as a direction this long, so the top
/// speed is `MAX_FLY_SPEED * FLY_BOOST`.
pub const FLY_BOOST: f32 = 2.0;
/// The highest a flier may go, as a world height (the zone's highest
/// mountains stand about 440 m).
pub const FLY_CEILING: f32 = 1000.0;
/// Vehicles (the client repo's docs/design/vehicles.md; the kinds and their
/// bounds are in `vehicles.rs`). How high over the floor under it an air
/// vehicle may climb, m. Lockstep with the client
/// (`tools/check_constant_lockstep.gd`).
pub const VEHICLE_MAX_HEIGHT: f32 = 120.0;
/// How close to the floor an air vehicle must be for anyone to get off, m:
/// a vehicle lands, it does not drop its riders. Lockstep with the client.
pub const VEHICLE_LAND_HEIGHT: f32 = 3.0;
/// How long after the last blow dealt or taken, or hostile spell cast, a
/// player may not take a seat: a vehicle is no way out of a fight.
pub const VEHICLE_COMBAT_LOCKOUT: Duration = Duration::from_secs(10);
/// The least time between one player's seat changes (boarding, leaving,
/// moving seat, summoning, putting away): what a stream of forged toggles
/// can make peers' screens draw.
pub const VEHICLE_CHANGE_COOLDOWN: Duration = Duration::from_secs(2);
/// The same between two places aboard one deck (into a seat, up out of it):
/// people sit down and get up as they walk about, so it is shorter, and as
/// long as the pose relay's own interval, which holds the same thing back.
pub const VEHICLE_PLACE_COOLDOWN: Duration = Duration::from_millis(500);
/// The least time between two relayed jumps from one player. An honest
/// client cannot jump again until it lands (0.7 s at its 7 m/s and 20 m/s²),
/// so this never clips a real jump, and it caps what a forged stream of
/// `jumping` flags can make peers' screens draw.
pub const JUMP_RELAY_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// The least time between two `PlayerPose` messages about one player (the
/// pose relay, `tick/pose_relay.rs`). The relay compares states, so a burst
/// of Sit and Stand inside it ends with the true pose told when it is up.
pub const POSE_RELAY_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// How long we keep integrating the last received direction after the
/// most recent Move message. Beyond this window, the connection is
/// treated as idle and integration stops — protects against a crashed
/// client visually running forward until the 10 s heartbeat timeout
/// fires. A single missed tick (50 ms) won't trigger this; ~10 missed
/// ticks (500 ms) will.
pub const STALE_MOVE_THRESHOLD: Duration = Duration::from_millis(500);
/// `ConnectToken` validity window. The launcher must hand off to the
/// game .exe and have it connect inside this many seconds.
pub const CONNECT_TOKEN_EXPIRE_SECS: u64 = 30;
/// renet's per-connection idle timeout (server-side). Independent of
/// our app-layer `HEARTBEAT_TIMEOUT` — covers transport-level loss too.
pub const NETCODE_TIMEOUT_SECS: i32 = 15;
/// Track 5 sub-task 3 — how long a dead enemy holds at its death pos
/// before EntityDespawn fires and the spawn point's respawn timer
/// arms. The GDScript `enemy.gd` uses 3s for normal mobs and 30s for
/// skinnable ones; server-authoritative version splits the difference
/// (sub-task 4's skinning support, when it lands, can branch on
/// MobTemplate.is_skinnable).
///
/// NOT to be confused with the unrelated `corpses::CORPSE_LINGER_SECS`
/// (player-corpse decay, days). This one is dead-ENEMY despawn timing;
/// renamed off the shared `CORPSE_LINGER_SECS` name (2026-07-17) so a
/// grep can't return both and edit the wrong one.
pub const ENEMY_DESPAWN_LINGER_SECS: f32 = 5.0;
/// Slack factor on the server-side range check for player attack
/// intents. The client computes its own player-to-target distance,
/// which can disagree with the server's view by snapshot-interpolation
/// lag and movement integration timing. 1.5× melee range gives the
/// client room to be slightly behind without rejecting legitimate
/// swings.
pub const ATTACK_RANGE_TOLERANCE: f32 = 1.5;
/// Floor on every aggressive mob's leash (`Entity::leash_range`), in metres.
/// An idle mob only turns on an attacker inside its leash, and a leash
/// defaults to twice the aggro radius, so a mob with a small radius (8 to
/// 12 m) could be nuked from 17 to 24 m out and never respond: inside spell
/// reach, outside its leash. Seen in play 2026-10-06 (a Wild Boar, leash
/// 20 m). The floor sits past every spell's reach (`Spell::reach`, 30 m by
/// default since 2026-10-19; a unit test checks every spell in spells.toml)
/// and past `RANGED_ATTACK_RANGE`, so nothing a spell or a bow can reach is
/// out of a mob's reach back. 30 m until spells reached 30 m themselves.
/// Mobs with an aggro radius of 0 (dev-spawned dummies) are left passive.
pub const MIN_LEASH_RANGE: f32 = 35.0;

/// The hate a pet's owner holds on a mob from the moment the pet engages it
/// (user call 2026-11-09): one point, inserted once and never added to, so a
/// mob whose only attacker was the pet turns on the owner when the pet dies
/// instead of walking home, while anyone who fought it outranks the owner.
/// A miss adds the same point for the swinger. Threat only, never credit.
pub const PET_OWNER_HATE_TOKEN: f32 = 1.0;

/// How long a mob or pet may be held at ground it cannot climb before it
/// gives up (the first hills, decision 6, EQ's rule): a chasing mob forgets
/// everyone and walks home, where it heals to full; a mob walking home warps
/// there; a pet following its owner warps to them; a pet chasing a target
/// drops it. No pathfinding exists, so a mob below a face has no way round.
/// 8 s, a knob.
pub const MOB_STUCK_SECS: f32 = 8.0;

/// How much closer to its goal a held mob or pet must come to count as no
/// longer stuck (`MOB_STUCK_SECS`): any step taken is not enough, or a mob
/// sliding along the foot of a face after a player walking the lip above would
/// never give up. A knob.
pub const STUCK_PROGRESS_M: f32 = 1.0;

/// A mob's or a pet's step that gets less than this share of the way it
/// aimed (a wall square in front of it) is held: it sets off along the wall
/// instead of pushing into it (`Entity::step_on`). There is no pathfinder;
/// this is what lets a mob round a house. A knob.
pub const DETOUR_BELOW: f32 = 0.5;

/// A mob walking along a wall turns for its goal again once this much of the
/// straight line to the goal is clear of everything a body would touch
/// (`Entity::step_on`). Long enough to be past the wall's end and not turn
/// back into it; short enough that a tree further on does not keep it on
/// the wall. A knob.
pub const DETOUR_LOOKAHEAD: f32 = 3.0;

/// How far along a wall a held mob looks for its end, each way, to choose
/// the shorter way round (`scout_way_round`). About as far as it could walk
/// before `MOB_STUCK_SECS` ends the attempt anyway. A knob.
pub const DETOUR_SCOUT_M: f32 = 24.0;

/// One at a time, for the tests that work every core of the machine (the
/// zone's proofs, the walk soak) and the one that keeps time by the wall
/// clock. Side by side the first only take turns at the cores, and the last
/// is woken late and skips ticks: forty ticks took 2.4 s of their 2.0, in two
/// runs of the suite, once a fifth proof ran beside the other four
/// (2026-12-24). A test that fails with it held leaves it poisoned; the rest
/// go on.
#[cfg(test)]
pub(crate) fn every_core() -> std::sync::MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// How far whoever a mob is after may move, metres, before the doors it has
/// found lead it nowhere are doors to it again (`Entity::shuns`). Less than
/// it is from one side of a wall to the other.
pub const DOOR_SHUN_M: f32 = 0.5;

/// How far off a doorway is, metres, that a mob which opens doors weighs
/// when it is held (`Entity::through`): round the corner of the house it is
/// held at, perhaps. Its clock (`MOB_STUCK_SECS`) gives it some twenty metres
/// of walking.
pub const DOOR_FAR_M: f32 = 18.0;

/// How far whoever it is after may move, metres, before a doorway it is
/// making for is given up and weighed again. Further than `DOOR_SHUN_M`: one
/// who walks about a room is still in that room.
pub const DOOR_THROUGH_M: f32 = 3.0;

/// How far a mob lines up before a door, and how far beyond it it has gone
/// through, metres clear of the shut leaf past its own radius.
pub const DOORWAY_CLEAR_M: f32 = 0.1;

/// A held mob that has had this long of steps all taken as aimed is no longer
/// held (`StuckClock`): it bumped something, went round, and is running
/// freely, whether or not it has gained on its target. A knob.
pub const STUCK_CLEAN_SECS: f32 = 1.0;

/// How long a chasing mob may be held below a face before it evades
/// (`Entity::is_evading`, WoW's rule, the user's call of 2026-11-05): from then
/// until it gives up, and on its walk home, it takes no damage. A short grace,
/// so a mob that brushes a face for a step in an honest fight is not immune.
/// A knob.
pub const EVADE_GRACE_SECS: f32 = 1.0;

/// How recently the slope rule must have refused a held mob's step for it to
/// count as held (`Entity::is_evading`): a mob that brushed a face once and
/// then moves freely after a fleeing target keeps its stuck clock, but is not
/// held, so it takes damage. Ten ticks. A knob.
pub const EVADE_REFUSAL_RECENT_SECS: f32 = 0.5;

/// How far a `/say` carries, in metres from the speaker (user, 2026-10-27:
/// "the volume of a conversation", 50 m). The eating emote and the jump relay
/// reach the same people: the room. It used to be the speaker's 3x3 AOI
/// neighbourhood of 120 m cells, so anyone 120 to 240 m away heard a say and
/// the reach moved with where the speaker stood in the cell. EQEmu's figure
/// is 200 units for a player's say (`EntityList::ChannelMessage`).
pub const SAY_RANGE: f32 = 50.0;
/// Maximum distance a ranged attack (`weapon.is_ranged == true`) can
/// connect at. Mirrors the GDScript `Combat.RANGED_RANGE = 25.0` so
/// bows / crossbows feel the same on server-authoritative combat. The
/// melee-tolerance multiplier isn't applied; ranged already has its
/// own headroom.
pub const RANGED_ATTACK_RANGE: f32 = 25.0;
/// How long a loot bag stays on the ground before EntityDespawn fires
/// and the server drops it. Mirrors the GDScript LootBag's
/// `despawn_timer.wait_time = 120` so existing loot-pickup behaviour
/// stays familiar.
pub const LOOT_BAG_LINGER_SECS: f32 = 120.0;
/// Maximum distance between the looter's server-cached position and
/// the bag for a `LootItem` / `LootAll` intent to be honoured. Matches
/// the GDScript LootBag.LOOT_RANGE constant; the click-to-loot UI on
/// the client already enforces the same range so a legitimate user
/// can't trip this check by accident.
pub const LOOT_PICKUP_RANGE: f32 = 6.0;

/// How close (metres) a group member must be to the kill to share in it: the
/// XP split, the quest journal tick, and an auto-split coin drop (measured
/// from the corpse). An alive filter sits on top for XP and journal credit
/// (see `award_kill`). 30 m until 2026-10-05, when the user set it to 200 m
/// for all three, knowing the trade-off: a group-mate in town shares from the
/// camps nearest town. See docs/design/group_loot_and_coin.md.
pub const GROUP_SHARE_RANGE: f32 = 200.0;

/// The global cooldown (spell batch step 4, decided 2026-10-05): after any
/// accepted cast, no spell may START for this long, Bard songs excepted on
/// both sides (twisting is casting songs back to back). Checked at CastStart
/// for a timed cast, so a refused caster loses no cast time, and at CastSpell
/// for an instant one. The client greys every gem for 2.25 s; the server's
/// limit sits a quarter second inside that so an honest fast player with
/// ordinary latency is never refused, while a modified client gains at most
/// that quarter second over an honest one. (EQ's gem refresh is quoted at
/// 1.5 to 2.25 s across eras.)
pub const GLOBAL_COOLDOWN: Duration = Duration::from_millis(2_000);

/// Bard songs (the rework of 2026-10-20, classic EQ's rules as Project 1999
/// keeps them, user decisions): the server pulses the bard's one active song
/// every `SONG_PULSE_SECS` (EQ's 6 s tick), and each pulse's effect lingers
/// `SONG_LINGER_SECS` after it (the low end of EQ's 12 to 18 s, so a
/// four-song twist on 3 s sings holds and a fifth song drops). The sing time
/// is the song's `cast_time` (3 s) and the cast-time gate enforces it, which
/// is what makes twisting a skill and an instant cycle a forgery. Movement
/// never interrupts a song (Selos' is a running song).
pub const SONG_PULSE_SECS: f32 = 6.0;
pub const SONG_LINGER_SECS: f32 = 12.0;
/// A song's strength grows with the bard's level (user, 2026-10-20: a level 1
/// bard must not be a level 50 one, and EQ scaled each song by level rather
/// than by rank): this fraction of the listed effect at the level the class
/// learns the song, climbing to the full effect at `SONG_FULL_AT_LEVEL`. A
/// song may carry its own start fraction (`Spell::song_scale_at_learn`):
/// Selos' Melody does, EQ's Selo's curve (+20% when learned of +65% at 50;
/// user, 2026-10-20: "our speed spell should match the scaling of the EQ
/// Selos'"); the rest use this. The data carries the level-50 values. Both
/// knobs; the client mirrors them in `bard_songs.gd` for the offline pulse
/// and the buff bar.
pub const SONG_SCALE_AT_LEARN: f32 = 0.4;
pub const SONG_FULL_AT_LEVEL: i32 = 50;

/// How often a damage-over-time spell ticks on a mob, a pet or a player
/// (spell batch step 5, decided 2026-10-05): every three seconds, dealing
/// `dps x 3` per tick, EQ's cadence. The client's own DoT model ticks at the
/// same rate, so the numbers on screen match the server's.
pub const DOT_TICK_SECS: f32 = 3.0;

/// How far apart (metres) two players may be for `InspectPlayer` to return a
/// paperdoll. Paperdoll slots are public and bags are excluded, so reading
/// one from across the world was only a minor disclosure (exploit audit
/// finding 10), but there was no reason to allow it. Sized as a backstop,
/// looser than the client's own 20 m check in `hud.gd`, so an honest player
/// is never refused over interpolation drift. Tuning knob.
pub const INSPECT_RANGE: f32 = 30.0;

/// Channel ids — kept in lockstep with `protocol/src/world.rs`. Slice 1
/// uses just two; the other two from `server_design.md` §3 (combat events,
/// system shutdown) get added when their handlers land.
pub const CHANNEL_SYSTEM: u8 = 0; // ReliableOrdered: Connect/Disconnect/Heartbeat/ConnectOk/Kick
pub const CHANNEL_POSITION: u8 = 1; // Unreliable: Move / Position

fn channels_config() -> Vec<ChannelConfig> {
    vec![
        ChannelConfig {
            channel_id: CHANNEL_SYSTEM,
            max_memory_usage_bytes: 64 * 1024,
            send_type: SendType::ReliableOrdered {
                resend_time: Duration::from_millis(150),
            },
        },
        ChannelConfig {
            channel_id: CHANNEL_POSITION,
            max_memory_usage_bytes: 32 * 1024,
            send_type: SendType::Unreliable,
        },
    ]
}

fn connection_config() -> ConnectionConfig {
    let chans = channels_config();
    ConnectionConfig {
        available_bytes_per_tick: 60_000,
        server_channels_config: chans.clone(),
        client_channels_config: chans,
    }
}

/// Bind the world UDP socket. Separated from `serve_with_socket` so tests
/// can grab an ephemeral port and read the bound address before starting
/// the tick task.
/// Every spell a class can ever cast (any level), by name. For tools and
/// tests that need a class's whole spell list.
pub fn class_spell_names(class: &str) -> Vec<String> {
    let mut names: Vec<String> = spells::all()
        .filter(|s| s.classes.iter().any(|c| c == class))
        .map(|s| s.name.clone())
        .collect();
    names.sort();
    names
}

pub fn bind_world_socket(world_bind: &str) -> std::io::Result<UdpSocket> {
    let socket = UdpSocket::bind(world_bind)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// Mint a renet `ConnectToken` signed with the shared netcode key. Called
/// from the auth handler when the launcher hits `RequestWorldToken`.
///
/// `account_id` (and the account's `is_gm` flag) are packed into the token's
/// `user_data` so the world server can attribute the connection back to an
/// account, and know whether it is a GM, without another DB round-trip on
/// `ClientConnected`. The token is signed with the netcode private key, so a
/// client cannot forge either field.
///
/// Returns `(token_bytes, expires_at_unix)` — the bytes are the wire form
/// the launcher hands to the game .exe.
pub fn mint_connect_token(
    cfg: &Config,
    advertised_endpoint: &str,
    char_id: u64,
    account_id: i64,
    is_gm: bool,
) -> anyhow::Result<(Vec<u8>, i64)> {
    let server_addr = world_public_addr(advertised_endpoint)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock before UNIX epoch")?;
    let expires_at_unix = (now.as_secs() + CONNECT_TOKEN_EXPIRE_SECS) as i64;

    // user_data is fixed at 256 bytes. We pack:
    //   [0..8]  account_id (LE u64)
    //   [8]     is_gm (0 / 1)
    //   [9..]   zeros (future: premium flag, group hint, etc.)
    // Keep the world-side `parse_*_from_user_data` helpers in tick/session.rs in step
    // with this layout.
    let mut user_data = [0u8; 256];
    user_data[..8].copy_from_slice(&account_id.to_le_bytes());
    user_data[8] = is_gm as u8;

    let token = ConnectToken::generate(
        now,
        WORLD_PROTOCOL_ID,
        CONNECT_TOKEN_EXPIRE_SECS,
        char_id,
        NETCODE_TIMEOUT_SECS,
        vec![server_addr],
        Some(&user_data),
        &cfg.netcode_private_key.0,
    )
    .context("ConnectToken::generate failed")?;

    let mut bytes = Vec::with_capacity(2048);
    token
        .write(&mut bytes)
        .context("ConnectToken::write failed")?;
    Ok((bytes, expires_at_unix))
}

/// Production entry — binds from `cfg.world_bind` and runs the tick loop
/// until `shutdown` turns true (a clean stop: everyone saved, see
/// `tick::session::shut_down_world`) or the loop fails. Either way it returns, so the
/// caller can end the process; an error comes back as an error, so a dead
/// world takes the process (and auth) down with it and systemd restarts it,
/// rather than auth handing out tokens for a world that is gone.
pub async fn serve(
    cfg: Arc<Config>,
    pool: SqlitePool,
    stop: tokio::sync::watch::Receiver<Stop>,
) -> anyhow::Result<()> {
    let socket = bind_world_socket(&cfg.world_bind)
        .with_context(|| format!("binding world UDP {}", cfg.world_bind))?;
    let local = socket.local_addr()?;
    tracing::info!(
        bind = %local,
        advertised = %cfg.world_endpoint,
        "world UDP listening (renet 2.0, Secure)"
    );
    let handle = serve_with_socket_until(cfg, pool, socket, stop).await?;
    handle.await??;
    Ok(())
}

/// Test / advanced entry — caller pre-binds the socket (e.g. on ephemeral
/// port) and hands it in. Returns immediately with the JoinHandle for the
/// tick task; caller can either `.await` it or drop it for fire-and-forget.
/// The loop runs until the process ends (no stop signal).
pub async fn serve_with_socket(
    cfg: Arc<Config>,
    pool: SqlitePool,
    socket: UdpSocket,
) -> anyhow::Result<JoinHandle<anyhow::Result<()>>> {
    // A receiver whose sender is gone reads its last value forever: never stop.
    let (_never, stop) = tokio::sync::watch::channel(Stop::Run);
    serve_with_socket_until(cfg, pool, socket, stop).await
}

/// As `serve_with_socket`, ending cleanly when `shutdown` turns true.
pub async fn serve_with_socket_until(
    cfg: Arc<Config>,
    pool: SqlitePool,
    socket: UdpSocket,
    stop: tokio::sync::watch::Receiver<Stop>,
) -> anyhow::Result<JoinHandle<anyhow::Result<()>>> {
    let public_addr = register_world_endpoint(&cfg.world_endpoint)
        .with_context(|| format!("resolving world_endpoint '{}'", cfg.world_endpoint))?;
    tracing::info!(
        advertised = %cfg.world_endpoint,
        resolved = %public_addr,
        "world address resolved; connect tokens will name it"
    );

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock before UNIX epoch")?;

    let server_config = ServerConfig {
        current_time: now,
        max_clients: MAX_CLIENTS,
        protocol_id: WORLD_PROTOCOL_ID,
        public_addresses: vec![public_addr],
        authentication: ServerAuthentication::Secure {
            private_key: cfg.netcode_private_key.0,
        },
    };

    let transport = NetcodeServerTransport::new(server_config, socket)
        .context("constructing NetcodeServerTransport")?;
    let server = RenetServer::new(connection_config());

    let handle = tokio::spawn(async move {
        let result = tick::run(cfg, pool, server, transport, stop).await;
        if let Err(e) = &result {
            tracing::error!(error = %e, "world tick loop exited with error");
        }
        result
    });
    Ok(handle)
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;

    #[test]
    fn a_literal_address_resolves_to_itself_and_a_name_to_an_address() {
        let lit = resolve_world_endpoint("203.0.113.9:7777").expect("literal");
        assert_eq!(lit.to_string(), "203.0.113.9:7777");
        // `localhost` resolves everywhere without DNS; the port rides along.
        let local = resolve_world_endpoint("localhost:7777").expect("localhost");
        assert!(local.ip().is_loopback() && local.port() == 7777);
        assert!(resolve_world_endpoint("no.such.host.invalid:7777").is_err());
        assert!(resolve_world_endpoint("not an endpoint").is_err());
    }

    #[test]
    fn the_stop_channel_starts_at_run() {
        assert_eq!(Stop::default(), Stop::Run);
        let (tx, rx) = tokio::sync::watch::channel(Stop::Run);
        assert_eq!(*rx.borrow(), Stop::Run);
        tx.send(Stop::AddressChanged).expect("a receiver is alive");
        assert_eq!(*rx.borrow(), Stop::AddressChanged);
    }
}
