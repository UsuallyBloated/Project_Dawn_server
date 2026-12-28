//! Rust GDExtension exposing a renet 2.0 client to GDScript.
//!
//! Wraps `RenetClient` + Secure-mode `NetcodeClientTransport` and bincode
//! ser/de against `protocol::world::*`. The wire format mirrors the server's
//! `crates/projectdawn-server` exactly via the shared `protocol` crate; any
//! drift would surface at compile time, not at runtime.
//!
//! Handled message types are decoded into typed signals: `ConnectOk`,
//! `Heartbeat`, `Kick`, `Position`, `EntitySpawn`, `EntityDespawn`,
//! `HealthUpdate`, `ManaUpdate`, `StaminaUpdate`, `CastStart`,
//! `CastComplete`, `CastFail`, `BuffSnapshot`, `Hit`, `Miss`, `Evade`,
//! `EntityDied`, `EnemySpawn`, `EntityTarget`, `PetSpawn`,
//! `InventorySnapshot`, `InventoryDelta`, `LootBagSpawn`,
//! `LootGranted`, `XpGained`. Other variants get bubbled up via
//! `unhandled_server_message(channel, bytes)` for forward-compat —
//! when their handlers land, add a typed `match` arm in `classify`
//! and a matching emit in `fire`.

// EntitySpawn signal carries 7 identity fields by design; godot-rust's
// `#[godot_api]` proc-macro expands declarations into 8-arg fns (self + args),
// tripping clippy's default 7-arg threshold. The lint fires on the macro
// invocation line, where `#[allow]` on the impl block doesn't reach. Suppress
// crate-wide.
#![allow(clippy::too_many_arguments)]

use bincode::config::standard as bincode_cfg;
use godot::classes::{INode, Node};
use godot::prelude::*;
use protocol::world::{ClientWorldMsg, Coins, MoveFrame, ServerWorldMsg, Vec3 as WireVec3};
use renet::{ChannelConfig, ConnectionConfig, RenetClient, SendType};
use renet_netcode::{ClientAuthentication, ConnectToken, NetcodeClientTransport};
use std::io::Cursor;
use std::net::UdpSocket;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Channel ids — must mirror the server's `crates/projectdawn-server/src/world/mod.rs`.
const CHANNEL_SYSTEM: u8 = 0;
const CHANNEL_POSITION: u8 = 1;

struct GdextNetExtension;

#[gdextension]
unsafe impl ExtensionLibrary for GdextNetExtension {}

/// `Node`-derived class so it can sit at the root of the `Net` autoload tree.
/// State is owned by the renet client + transport; `was_connected` tracks
/// the connected/disconnected edge so we only emit transport_* signals once
/// per state change.
#[derive(GodotClass)]
#[class(base=Node)]
pub struct NetClient {
    base: Base<Node>,
    client: Option<RenetClient>,
    transport: Option<NetcodeClientTransport>,
    was_connected: bool,
}

#[godot_api]
impl INode for NetClient {
    fn init(base: Base<Node>) -> Self {
        Self {
            base,
            client: None,
            transport: None,
            was_connected: false,
        }
    }
}

#[godot_api]
impl NetClient {
    /// Renet handshake completed; safe to send the app-layer `Connect` message.
    #[signal]
    fn transport_connected();

    /// Renet handshake or session torn down. `reason` is best-effort human text.
    #[signal]
    fn transport_disconnected(reason: GString);

    /// Server accepted the app-layer `Connect`. Carries the local player's
    /// identity so the game can initialize PlayerStats before world entry.
    /// Source of truth is the server's CharacterSpawn (DB-loaded); launcher
    /// doesn't need to relay these.
    #[signal]
    fn connect_ok(
        player_id: i64,
        name: GString,
        race: GString,
        class: GString,
        level: i64,
        is_gm: bool,
    );

    /// Server sent a `Kick`. `code` is the `KickCode` variant name.
    #[signal]
    fn kicked(reason: GString, code: GString);

    /// The kick just received says when a relogin will be accepted
    /// (`reconnect_after_secs`: a duplicate login refused while the old body
    /// lingers linkdead). Emitted immediately BEFORE `kicked`, and only when
    /// the server sent a time, so `kicked` keeps its two arguments and a
    /// client that never connects this signal loses nothing but the
    /// countdown.
    #[signal]
    fn kick_retry_after(secs: i64);

    /// Server position broadcast. `sequence` echoes the last accepted Move seq.
    #[signal]
    fn position(id: i64, pos: Vector3, vel: Vector3, yaw: f32, sequence: i64);

    /// Server announces a new entity in the recipient's AOI (slice 3: same
    /// zone, no spatial filter). Carries identity fields the client needs on
    /// first sight; ongoing Positions stay lean. 7 args — clippy threshold
    /// is 7, godot-rust prepends self → 8; allow at impl-block level.
    #[signal]
    fn entity_spawn(
        id: i64,
        name: GString,
        race: GString,
        class: GString,
        level: i64,
        pos: Vector3,
        yaw: f32,
    );

    /// Server announces an entity left the recipient's AOI (disconnect for
    /// player entities; future: out-of-range, despawn timer, etc.).
    #[signal]
    fn entity_despawn(id: i64);

    /// Track 4 resource bars — relayed from the owning client's broadcast.
    /// The owning client is the authority on the value; the server is a
    /// fan-out relay until Track 6 lifts authority server-side.
    #[signal]
    fn health_update(id: i64, hp: f32, max_hp: f32);

    #[signal]
    fn mana_update(id: i64, mp: f32, max_mp: f32);

    #[signal]
    fn stamina_update(id: i64, stamina: f32, max: f32);

    /// Track 4 sub-task 2 cast bar — relayed from the owning client's
    /// broadcast (no server validation in Track 4). `duration` is the
    /// remaining seconds the receiver should run the bar for; for the
    /// initial broadcast it equals the full cast time, for a late-joiner
    /// seed it equals `total - elapsed`.
    #[signal]
    fn cast_start(caster: i64, spell_name: GString, duration: f32);

    #[signal]
    fn cast_complete(caster: i64, spell_name: GString);

    #[signal]
    fn cast_fail(caster: i64, reason: GString);

    /// The server refused one of our `UseSkill`s (client-authority audit
    /// item 6): the skill's name, so the client drops the cooldown it
    /// started, and the reason for the chat line.
    #[signal]
    fn skill_fail(skill_name: GString, reason: GString);

    /// One of our faction standings (factions, 2026-10-23): on entering the
    /// world, after a change, after a GM set. `level` is 0 Scowls to 8 Ally.
    #[signal]
    fn faction_update(faction_id: GString, name: GString, standing: f64, level: i64);

    /// Our alignment score as the server holds it.
    #[signal]
    fn alignment_update(score: f64);

    /// Track 4 sub-task 4 combat events. `dmg_type` is the u8
    /// discriminant of `protocol::world::DamageType` (mirror of
    /// NetProtocol.DamageType on the GDScript side).
    #[signal]
    fn hit(attacker: i64, target: i64, amount: i64, crit: bool, dmg_type: i64);

    /// PD_W0025 — a server-authoritative weapon proc landed. Same shape as a
    /// hit plus the proc's display name, so the client renders "<proc_name> for
    /// <amount>" with the elemental flash for `dmg_type`.
    #[signal]
    fn proc_triggered(
        attacker: i64,
        target: i64,
        proc_name: GString,
        amount: i64,
        crit: bool,
        dmg_type: i64,
    );

    // ── PD_W0028 — the trade window (docs/design/trade_window.md). ──
    #[signal]
    fn trade_opened(partner_id: i64, partner_name: GString);

    /// Full state of ONE side's offer after any edit. `mine` = my side vs
    /// the partner's. `item_paths` / `counts` are TRADE_SLOTS long; an
    /// empty path means an empty window slot.
    #[signal]
    fn trade_offer_update(
        mine: bool,
        item_paths: PackedStringArray,
        counts: PackedInt32Array,
        platinum: i64,
        gold: i64,
        silver: i64,
        copper: i64,
    );

    #[signal]
    fn trade_accept_state(you: bool, them: bool);

    #[signal]
    fn trade_closed(committed: bool, reason: GString);

    #[signal]
    fn miss(attacker: i64, target: i64);

    #[signal]
    fn evade(attacker: i64, target: i64);

    /// Track 4 sub-task 5 — fired when a peer dies. Receivers play a
    /// fall-over animation; respawn is implied by the next HealthUpdate
    /// with hp > 0 (no separate Respawn variant by design).
    #[signal]
    fn entity_died(id: i64);

    /// Track 5 sub-task 2 — server announces a server-spawned enemy at
    /// `pos`. `id` is in the reserved enemy-id partition
    /// (`>= ENEMY_ID_BASE`) so the client can disambiguate from player
    /// EntitySpawns by id alone.
    #[signal]
    fn enemy_spawn(
        id: i64,
        mob_name: GString,
        level: i64,
        max_hp: f32,
        hp: f32,
        pos: Vector3,
        yaw: f32,
    );

    /// Track 5 sub-task 2 — server-driven aggro replication. Fired when
    /// an enemy switches target (acquires / drops). `target_id == 0`
    /// encodes `None` (drop / no target); a non-zero value is the
    /// targeted entity's id (player char_id or another enemy id).
    /// Zero is safe because id minting starts at 1 on the server-side
    /// for both partitions.
    #[signal]
    fn entity_target(id: i64, target_id: i64);

    /// Track 11 — server announces a player-owned pet at `pos`. `id` is
    /// in the reserved pet partition (`>= PET_ID_BASE`) so the client
    /// can disambiguate from EnemySpawn / EntitySpawn by id alone.
    /// `owner` is the summoner's char_id (always in the player range).
    #[signal]
    fn pet_spawn(
        id: i64,
        owner: i64,
        pet_name: GString,
        level: i64,
        max_hp: f32,
        hp: f32,
        pos: Vector3,
        yaw: f32,
    );

    /// PD_W0028: the spawn just emitted (`enemy_spawn` / `pet_spawn`) is the
    /// creature that was `old_id`, under a new id: a charm landing or ending.
    /// A separate signal so the spawn signals keep their arity; emitted
    /// right after the spawn, so the new node already exists.
    #[signal]
    fn entity_replaced(old_id: i64, new_id: i64);

    /// Track 13.2 — full inventory snapshot privately seeded to the
    /// owning client on EnterWorld. Parallel arrays: locations[i] /
    /// slots[i] / item_paths[i] / counts[i] all describe the same
    /// entry. Empty arrays = empty inventory. Receiving the
    /// snapshot tells the client to flip into "render from server
    /// state" mode in launcher mode (legacy local Inventory autoload
    /// kept for solo / Test Room).
    #[signal]
    fn inventory_snapshot(
        locations: PackedStringArray,
        slots: PackedInt32Array,
        item_paths: PackedStringArray,
        counts: PackedInt32Array,
    );

    /// Track 13.2 — single-slot mutation. `item_path` is empty when the
    /// slot is now empty (server's wire-side `Option::None`); a non-
    /// empty path means the slot now holds `(item_path, count)`.
    /// Counts < 0 shouldn't happen (server validates) but the i64
    /// width on the FFI boundary is conservative.
    #[signal]
    fn inventory_delta(location: GString, slot: i64, item_path: GString, count: i64);

    /// Track 5 sub-task 4 — server-owned loot bag landed in the AOI.
    /// `items` is parallel arrays of (path, count) so the FFI stays
    /// flat (PackedStringArray + PackedInt32Array for the count
    /// column). `bag_id` is in the LOOT_BAG_ID_BASE partition so the
    /// client routes ongoing EntityDespawn by id alone.
    #[signal]
    fn loot_bag_spawn(
        bag_id: i64,
        pos: Vector3,
        item_paths: PackedStringArray,
        item_counts: PackedInt32Array,
        coin_platinum: i64,
        coin_gold: i64,
        coin_silver: i64,
        coin_copper: i64,
        creature_name: GString,
    );

    /// PD_W0019 — corpse / resurrection Slice 1. A player corpse spawned in AOI;
    /// the client renders a body + "<owner_name>'s corpse" nameplate. `owner_id`
    /// is the dead player's char_id (so the owner can tell it's theirs).
    #[signal]
    fn corpse_spawn(corpse_id: i64, owner_id: i64, owner_name: GString, pos: Vector3);

    /// PD_W0020 — corpse / resurrection Slice 2. A corpse's contents (owner-only).
    /// Items flattened to parallel path/count arrays + four coin ints, like
    /// `loot_bag_spawn`. The client populates the corpse's loot window from this.
    #[signal]
    fn corpse_contents(
        corpse_id: i64,
        item_paths: PackedStringArray,
        item_counts: PackedInt32Array,
        coin_platinum: i64,
        coin_gold: i64,
        coin_silver: i64,
        coin_copper: i64,
    );

    /// PD_W0022 — corpse / resurrection Slice 3. A Cleric/Paladin offered to
    /// resurrect the local player's corpse; the client shows an accept/decline
    /// prompt. `xp_percent` is for the prompt text only.
    #[signal]
    fn resurrect_offer(corpse_id: i64, caster_name: GString, xp_percent: i64);

    /// PD_W0022 — server-forced reposition (a resurrection summon). The client
    /// snaps its local player to `pos`.
    #[signal]
    fn teleport(pos: Vector3);

    /// The world clock's hour, in [0, 24): sent as the player enters the
    /// world and re-sent to everyone about once a minute. The client's sky
    /// runs on its own clock between sends and uses this to stay in step
    /// with every other player.
    #[signal]
    fn time_of_day(hour: f64);

    /// The hunger window: the local player's food and water counters in
    /// seconds of fullness, the cap, and the drain per real second right
    /// now (0 while dead). Sent on entering the world, after any eat or
    /// drink, on a stage change, on death and respawn, and about once a
    /// minute; the client runs the bars down between sends.
    #[signal]
    fn hunger_update(hunger_secs: f64, thirst_secs: f64, cap_secs: f64, drain_per_sec: f64);

    /// PD_W0033 — the air the local player has left, of what its Swimming
    /// skill gives it, in seconds. Sent on entering the world, about twice a
    /// second while the air is not full, and when it fills or runs out. The
    /// server keeps the air and deals the drowning; this only draws the bar.
    #[signal]
    fn breath_update(air_secs: f64, full_secs: f64);

    /// PD_W0033 — the utility skills' scores (Swimming), parallel arrays of
    /// (key, score), emitted right after `skill_progress_snapshot` on
    /// entering the world. A separate signal so that one keeps its six
    /// arguments.
    #[signal]
    fn utility_skill_snapshot(keys: PackedStringArray, scores: PackedInt32Array);

    /// A player you can see began a jump (never your own). The client
    /// plays a hop on that body; the server moves nobody for it.
    #[signal]
    fn player_jumped(id: i64);

    /// PD_W0033 — what a player you can see is doing (never your own), as
    /// the server works it out: "standing", "crouching", "sitting", "lying"
    /// (a feign death), "swimming" or "flying". On a change, and after the
    /// `entity_spawn` that shows you a player who is not standing. The pose
    /// relay, the client repo's docs/design/pose_relay.md; cosmetic.
    #[signal]
    fn player_pose(id: i64, pose: GString);

    /// PD_W0035 — a door opened or shut (its number is its place among the
    /// obstacle file's doors, the same on both sides). Sent to everyone in
    /// the world.
    #[signal]
    fn door_state(door: i64, open: bool);

    /// PD_W0035 — on entering the world: the doors standing open. Every other
    /// door is shut, whatever this client last heard.
    #[signal]
    fn door_states(open: PackedInt32Array);

    /// PD_W0036 — a vehicle in view (vehicles, the client repo's
    /// docs/design/vehicles.md): its id (the vehicle range, from
    /// 4,000,000,000), its kind's id in the vehicle table ("griffon",
    /// "ornithopter", "gyrocopter"), its owner, where its hull's middle is
    /// and its heading. It goes with the ordinary `entity_despawn`. Sent
    /// before the spawn of anyone aboard it.
    #[signal]
    fn vehicle_spawn(id: i64, kind: GString, owner: i64, pos: Vector3, yaw: f32);

    /// PD_W0036 — where a vehicle is: every tick while someone is at its
    /// helm, a keepalive while it is parked. `sequence` only rises;
    /// `driver_ack` is the sequence of the driver's last Move the server
    /// took into this position (the driver's own prediction), 0 with nobody
    /// at the helm. On the position channel: it can arrive before the
    /// `vehicle_spawn` it belongs to.
    #[signal]
    fn vehicle_position(id: i64, pos: Vector3, yaw: f32, sequence: i64, driver_ack: i64);

    /// PD_W0036 — which vehicle a player is aboard and in which seat (0 the
    /// helm, 254 on its deck); `vehicle` is 0 when they are on foot again. For
    /// your own character too, and after the `entity_spawn` that shows someone
    /// aboard to a newcomer. While aboard a player has no `position` of their
    /// own: they are where their seat is, or on the deck at `deck_pos` facing
    /// `deck_yaw`, in the vehicle's frame (zeros for a seat).
    #[signal]
    fn player_aboard(id: i64, vehicle: i64, seat: i64, deck_pos: Vector3, deck_yaw: f32);

    /// PD_W0036 — where a player on a vehicle's deck is, in the vehicle's own
    /// frame: your own every tick (`sequence` is that of your last Move the
    /// server has heard), anyone else's when it changes, with a keepalive. On
    /// the position channel: it can arrive before the `player_aboard` it
    /// belongs to.
    #[signal]
    fn passenger_position(id: i64, vehicle: i64, deck_pos: Vector3, deck_yaw: f32, sequence: i64);

    /// The memorized spell bar as the server holds it (index = gem, "" =
    /// empty); `seeded` false means the server holds none yet and the client
    /// may offer its own once. Client-authority audit fix 5.
    #[signal]
    fn spell_gems(gems: PackedStringArray, seeded: bool);

    /// Track 5 sub-task 4 — private confirmation that the local
    /// player's LootItem / LootAll intent landed and the server has
    /// transferred `count` of `item_path` into our inventory. The
    /// GDScript handler loads the path → ItemData and calls
    /// Inventory.add_item.
    #[signal]
    fn loot_granted(item_path: GString, count: i64);

    /// PD_W0014 — a loot attempt was refused (not the owning group, or
    /// not this player's Round Robin turn). The GDScript handler logs
    /// `reason` to the combat log.
    #[signal]
    fn loot_rejected(reason: GString);

    /// PD_W0014 — private one-line group notice (e.g. a group-mate toggled
    /// `/autosplit`). The GDScript handler logs `text` to the combat log.
    #[signal]
    fn group_notice(text: GString);

    /// PD_W0018 — private kill / quest xp update. The server owns xp + leveling
    /// now, so `current` / `to_next` are the authoritative xp into the current
    /// level + that level's band. The GDScript handler mirrors them onto the bar
    /// and does NOT level up locally (that arrives via `level_up`).
    #[signal]
    fn xp_gained(amount: i64, current: i64, to_next: i64);

    /// PD_W0023 — private quest kill credit. RETIRED as of PD_W0024 (the
    /// server counts kills itself and drives the journal via
    /// `quest_progress`); the server no longer sends it, but the signal stays
    /// wired in case an old server build is on the other end.
    #[signal]
    fn kill_credit(mob_name: GString);

    /// PD_W0024 — private quest-journal seed on EnterWorld. Parallel arrays:
    /// `active_ids[i]` is an active quest whose per-objective progress is the
    /// next `objective_counts[i]` values of `progress_flat` (flattened
    /// because signal args are flat Packed arrays). `completed` is every
    /// quest id this character has ever turned in. GDScript rebuilds the
    /// journal from this — the journal survives relog/restart now.
    #[signal]
    fn quest_snapshot(
        active_ids: PackedStringArray,
        objective_counts: PackedInt32Array,
        progress_flat: PackedInt32Array,
        completed: PackedStringArray,
    );

    /// PD_W0024 — one objective counter moved on an active quest. `count` is
    /// the new absolute value. Replaces `kill_credit` as the journal driver:
    /// GDScript sets the count and re-renders; no client-side counting.
    #[signal]
    fn quest_progress(quest_id: GString, objective_index: i64, count: i64);

    /// PD_W0024 — a quest accept / abandon / turn-in was refused. GDScript
    /// prints `reason` to the combat log; `rollback` (accept-phase only) tells
    /// it to undo the optimistic journal add.
    #[signal]
    fn quest_rejected(quest_id: GString, reason: GString, rollback: bool);

    /// PD_W0024 — a turn-in succeeded and paid out (XP rides `xp_gained` /
    /// `level_up` as usual). GDScript flips the journal entry to COMPLETED
    /// off this, never optimistically.
    #[signal]
    fn quest_completed(quest_id: GString);

    /// PD_W0018 — server-authoritative level change (up on xp gain, DOWN on a
    /// death penalty). The GDScript handler sets the level, mirrors the bar, and
    /// applies the matching intrinsic stat deltas; new max pools arrive via the
    /// resource updates.
    #[signal]
    fn level_up(new_level: i64, xp: i64, xp_to_next: i64);

    /// Track 14 follow-up — server-authoritative coins. Fired after
    /// vendor BuyItem / SellItem applies (and any future coin-mutating
    /// flow lands). Carries the full four-tier wallet; GDScript
    /// subscribers (PlayerStats) overwrite the local stacks and emit
    /// `coins_changed`.
    #[signal]
    fn coins_update(platinum: i64, gold: i64, silver: i64, copper: i64);

    /// PD_W0015 — Banker, slice 1. The player's current bank balance (four
    /// tiers). The GDScript handler updates the BankWindow.
    #[signal]
    fn bank_snapshot(platinum: i64, gold: i64, silver: i64, copper: i64);

    /// PD_W0015 — Banker, slice 1. A bank action was refused; GDScript logs it.
    #[signal]
    fn bank_rejected(reason: GString);

    /// PD_W0017 — Camp, slice B. The server's `/camp` countdown state: `active`
    /// true with `remaining_secs` when a camp starts, false (remaining 0) when it
    /// is cancelled. Completion is signalled by the clean disconnect, not here.
    /// GDScript drives the HUD countdown label from this.
    #[signal]
    fn camp_update(remaining_secs: i64, active: bool);

    /// PD_W0016 — Banker, slice 2. Full contents of one item vault (`shared`
    /// picks personal vs account-shared). Parallel arrays of (slot, item_path,
    /// count) for filled slots. The GDScript handler repaints the vault grid.
    /// Since PD_W0032 four more parallel arrays carry what the bags banked in
    /// the vault hold: (vault slot of the bag, inner slot, item_path, count).
    #[signal]
    fn bank_item_snapshot(
        shared: bool,
        slots: PackedInt32Array,
        item_paths: PackedStringArray,
        counts: PackedInt32Array,
        bag_slots: PackedInt32Array,
        bag_inner_slots: PackedInt32Array,
        bag_item_paths: PackedStringArray,
        bag_counts: PackedInt32Array,
    );

    /// Track 6 sub-task 5 — server forwarded a group invite. Client
    /// shows an accept/reject UI; on accept the GDScript handler
    /// fires `send_group_accept_invite(from_id)`.
    #[signal]
    fn group_invited(from_id: i64, from_name: GString);

    /// Track 6 sub-task 5 — server-authoritative group roster update.
    /// `member_ids`, `member_names`, `member_levels` and `member_classes`
    /// are parallel arrays (the last two since PD_W0031; the class is the
    /// full name, "Warrior"). Empty arrays signal the group dissolved
    /// (last-member or kicked-self notification).
    #[signal]
    fn group_roster(
        group_id: i64,
        leader_id: i64,
        member_ids: PackedInt64Array,
        member_names: PackedStringArray,
        loot_mode: i64,
        member_levels: PackedInt32Array,
        member_classes: PackedStringArray,
    );

    /// Track 6 — damage-shield reflect. Fanned to all peers when a
    /// player's DamageShield buff reflects damage back at an attacker
    /// (Thorns / Spellshield). Clients use this for combat-log
    /// attribution and floating-number rendering on the attacker.
    #[signal]
    fn damage_shield_trigger(defender: i64, attacker: i64, amount: i32, shield_name: GString);

    /// Track 4 sub-task 3 buff snapshot. `names` and `durations` are
    /// parallel arrays — entry i is one buff. Empty arrays mean "no
    /// active buffs". Receiver should replace any previously-tracked
    /// buff list for `target` with these values.
    #[signal]
    fn buff_snapshot(target: i64, names: PackedStringArray, durations: PackedFloat32Array);

    /// Track 18.1 — single-skill advance event. `kind` is 0 = weapon,
    /// 1 = armor, 2 = casting. GDScript subscribers update the
    /// matching autoload's cached score for `key` and emit
    /// `skill_advanced` so the character window repaints.
    #[signal]
    fn skill_progress_update(kind: u8, key: GString, new_score: i32);

    /// Track 18.1 — full skill snapshot fanned once on enter-world.
    /// Each map is parallel arrays of (key, score). Subscribers
    /// overwrite their local caches so the character window starts
    /// with authoritative state.
    #[signal]
    fn skill_progress_snapshot(
        weapon_keys: PackedStringArray,
        weapon_scores: PackedInt32Array,
        armor_keys: PackedStringArray,
        armor_scores: PackedInt32Array,
        casting_keys: PackedStringArray,
        casting_scores: PackedInt32Array,
    );

    /// Server-initiated app-layer Heartbeat (informational).
    #[signal]
    fn heartbeat();

    /// Inbound chat message fanned by the server. `channel` is the
    /// `ChatChannel` enum encoded as an int matching its discriminant
    /// (Say=0, Ooc=1, Group=2, Tell=3, Guild=4, Raid=5, Auction=6,
    /// System=7, Shout=8). GDScript subscribers route into CombatLog
    /// based on channel.
    #[signal]
    fn chat_message(speaker: GString, channel: i64, text: GString, lang: GString);

    /// Reply to a `send_inspect_player` request. `slot_keys` are
    /// `EquipSlot` discriminants (Weapon=0, Offhand=1, Head=2, Chest=3,
    /// Legs=4, Feet=5, Hands=6, Ring=7, Neck=8, Ammo=9); `item_paths` are the
    /// matching `.tres` resource paths. Empty arrays mean the target
    /// wasn't found or wasn't in-world.
    #[signal]
    fn inspect_result(
        target_char_id: i64,
        target_name: GString,
        slot_keys: PackedInt32Array,
        item_paths: PackedStringArray,
    );

    /// Catch-all for ServerWorldMsg variants slice 1 doesn't decode into a
    /// typed signal yet. GDScript can ignore until a future track wires them.
    #[signal]
    fn unhandled_server_message(channel: i64, bytes: PackedByteArray);

    /// Build a renet client from a serialized `ConnectToken` and start the
    /// transport handshake. `world_endpoint` is informational — the actual
    /// server address is signed inside the token, so this param exists for
    /// caller-side logging only and is otherwise unused.
    ///
    /// Returns false on bad token / socket / clock errors. Caller should
    /// listen for `transport_connected` (success) or `transport_disconnected`
    /// (failure) rather than treating `true` as "connected now".
    #[func]
    fn connect_to_server(&mut self, token_bytes: PackedByteArray, world_endpoint: GString) -> bool {
        let _ = world_endpoint;
        let bytes_vec: Vec<u8> = token_bytes.to_vec();
        let token = match ConnectToken::read(&mut Cursor::new(&bytes_vec[..])) {
            Ok(t) => t,
            Err(e) => {
                godot_error!("[gdext_net] ConnectToken::read failed: {e}");
                return false;
            }
        };
        let socket = match UdpSocket::bind("0.0.0.0:0") {
            Ok(s) => s,
            Err(e) => {
                godot_error!("[gdext_net] UDP bind failed: {e}");
                return false;
            }
        };
        if let Err(e) = socket.set_nonblocking(true) {
            godot_error!("[gdext_net] socket set_nonblocking failed: {e}");
            return false;
        }
        let now = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d,
            Err(_) => {
                godot_error!("[gdext_net] system clock before UNIX epoch");
                return false;
            }
        };
        let auth = ClientAuthentication::Secure {
            connect_token: token,
        };
        let transport = match NetcodeClientTransport::new(now, auth, socket) {
            Ok(t) => t,
            Err(e) => {
                godot_error!("[gdext_net] NetcodeClientTransport::new failed: {e}");
                return false;
            }
        };
        self.client = Some(RenetClient::new(connection_config_matching_server()));
        self.transport = Some(transport);
        self.was_connected = false;
        true
    }

    /// Tear down the transport and drop the client. Idempotent.
    #[func]
    fn disconnect_now(&mut self) {
        if let Some(t) = self.transport.as_mut() {
            t.disconnect();
        }
        self.client = None;
        self.transport = None;
        self.was_connected = false;
    }

    /// True only when the renet handshake has completed AND the connection
    /// is still live. Named `is_world_connected` so it doesn't shadow the
    /// inherited `Object::is_connected(signal, callable)`.
    #[func]
    fn is_world_connected(&self) -> bool {
        self.client
            .as_ref()
            .map(|c| c.is_connected())
            .unwrap_or(false)
    }

    /// Round trip to the world server in milliseconds: renet's own estimate,
    /// taken off the acks of the packets the game actually sends and
    /// smoothed (each new sample weighs an eighth), so it measures the UDP
    /// path play runs on rather than an ICMP ping. 0.0 before the first ack
    /// or with no client. Read by `Net.get_rtt_ms` for `/ping`.
    #[func]
    fn rtt_ms(&self) -> f64 {
        self.client
            .as_ref()
            .map(|c| c.rtt() * 1000.0)
            .unwrap_or(0.0)
    }

    /// Renet's packet-loss estimate for the world connection, 0.0 to 1.0,
    /// over its recent window; 0.0 with no client.
    #[func]
    fn packet_loss(&self) -> f64 {
        self.client.as_ref().map(|c| c.packet_loss()).unwrap_or(0.0)
    }

    /// Pump renet for one frame. Call from `_process(delta)` in GDScript.
    #[func]
    fn poll(&mut self, delta: f64) {
        let dt = Duration::from_secs_f64(delta.max(0.0));
        let pending = self.tick_renet(dt);
        self.fire(pending);
    }

    /// Send the app-layer `Connect` on channel 0. Server replies with
    /// `ConnectOk` (→ `connect_ok` signal) or `Kick` (→ `kicked` signal).
    /// `session_token` must be exactly 32 raw bytes — i.e. `bytes.from_hex_string`
    /// of the launcher's hex token, NOT the hex string itself.
    #[func]
    fn send_app_connect(
        &mut self,
        session_token: PackedByteArray,
        char_id: i64,
        client_version: GString,
    ) -> bool {
        let token_vec = session_token.to_vec();
        if token_vec.len() != 32 {
            godot_error!(
                "[gdext_net] session_token must be 32 bytes; got {}",
                token_vec.len()
            );
            return false;
        }
        let mut token = [0u8; 32];
        token.copy_from_slice(&token_vec);
        let msg = ClientWorldMsg::Connect {
            session_token: token,
            char_id: char_id as u64,
            client_version: client_version.to_string(),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    #[func]
    fn send_disconnect(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::Disconnect)
    }

    /// Track 4 follow-up E: client signals it has left the lobby. Server
    /// gates EntitySpawn / Position fan-out on this so peers don't see
    /// ghost bodies while the local player is at the Enter World screen.
    #[func]
    fn send_enter_world(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::EnterWorld)
    }

    #[func]
    fn send_heartbeat(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::Heartbeat)
    }

    /// Send a Move intent on the unreliable position channel. Server clamps
    /// `direction` to unit length and applies the speed cap; we just relay it.
    /// `yaw` is the body's facing (PD_W0029), relayed to peers as sent.
    /// `crouching` (PD_W0033) is read by the server into the pose other
    /// players see and nothing else. `frame` (PD_W0036) says where the sender
    /// has its own body, which is what the direction and the facing are
    /// measured against: 0 in the world, 1 in a seat aboard a vehicle, 2 on a
    /// vehicle's deck (the vehicle's frame).
    #[func]
    fn send_move(
        &mut self,
        sequence: i64,
        direction: Vector3,
        jumping: bool,
        yaw: f32,
        crouching: bool,
        frame: i64,
    ) -> bool {
        let msg = ClientWorldMsg::Move {
            sequence: sequence.max(0) as u32,
            direction: WireVec3 {
                x: direction.x,
                y: direction.y,
                z: direction.z,
            },
            jumping,
            yaw,
            crouching,
            frame: match frame {
                1 => MoveFrame::Seat,
                2 => MoveFrame::Deck,
                _ => MoveFrame::World,
            },
        };
        self.send_app(CHANNEL_POSITION, &msg)
    }

    // (Track 6 removed `send_resource_update`. Resources are now
    // server-authoritative: HP/MP/Stamina come from the DB at spawn and
    // mutate via server-side regen + combat. The client receives
    // HealthUpdate / ManaUpdate / StaminaUpdate as the source of truth.)

    /// Track 6 — owning client transitions to seated. Server uses this to
    /// scale regen rates server-side; movement auto-stands on either side.
    #[func]
    fn send_sit(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::Sit)
    }

    /// Outbound chat. `channel` matches the discriminant emitted by the
    /// `chat_message` receive signal (Say=0, Ooc=1, Tell=3, Shout=8 are
    /// the wired-up ones; other values fan back to the sender only via
    /// the server's drop-through). `target_name` is empty for everything
    /// except Tell. Returns false on unknown channel or send failure.
    #[func]
    fn send_chat(&mut self, channel: i64, text: GString, target_name: GString) -> bool {
        let Some(ch) = int_to_chat_channel(channel) else {
            return false;
        };
        let target = target_name.to_string();
        let target_opt = if target.is_empty() {
            None
        } else {
            Some(target)
        };
        let msg = ClientWorldMsg::Chat {
            channel: ch,
            text: text.to_string(),
            target_name: target_opt,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Request the equipped-items snapshot for another in-world player.
    /// Server replies privately with `inspect_result`.
    #[func]
    fn send_inspect_player(&mut self, target_char_id: i64) -> bool {
        let msg = ClientWorldMsg::InspectPlayer { target_char_id };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 6 — owning client stands up. Pair to `send_sit`.
    #[func]
    fn send_stand(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::Stand)
    }

    /// Camp slice B — begin a voluntary `/camp` logout. Server gates on the
    /// player being seated and runs the countdown; the client mirrors it via the
    /// `camp_update` signal.
    #[func]
    fn send_camp(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::Camp)
    }

    /// Camp slice B — abort an in-progress `/camp` countdown. Pair to `send_camp`.
    #[func]
    fn send_cancel_camp(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::CancelCamp)
    }

    /// PD_W0018 — raw XP grant. DEV-ONLY server-side as of PD_W0023 (the server
    /// requires PD_DEV_CMDS, like Full Heal): kept for the Test Panel leveling
    /// buttons. Real quest turn-ins go through `send_complete_quest`.
    #[func]
    fn send_grant_quest_xp(&mut self, amount: i32) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::GrantQuestXp { amount })
    }

    /// PD_W0023 — quest turn-in by id. The server looks the id up in its own
    /// quest table, computes the XP itself, records the completion (a quest
    /// pays once per character, ever), and replies with `XpGained` / `LevelUp`.
    /// As of PD_W0024 it also requires every server-counted objective met,
    /// else a `quest_rejected` comes back.
    #[func]
    fn send_complete_quest(&mut self, quest_id: GString) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::CompleteQuest {
                quest_id: quest_id.to_string(),
            },
        )
    }

    // ── PD_W0028 — the trade window (docs/design/trade_window.md). ──
    /// Open a trade with the player `target_id` (a char id). The holding-
    /// click path sends this; the server opens instantly for both parties.
    #[func]
    fn send_trade_request(&mut self, target_id: i64) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::TradeRequest {
                target_id: target_id.max(0) as u64,
            },
        )
    }

    /// Place the stack at `(from_location, from_slot)` into my `window_slot`
    /// (0..8). `from_location = "cursor"` parks the held stack first.
    #[func]
    fn send_trade_offer_item(
        &mut self,
        window_slot: i64,
        from_location: GString,
        from_slot: i64,
    ) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::TradeOfferItem {
                window_slot: window_slot.clamp(0, 255) as u8,
                from_location: from_location.to_string(),
                from_slot: from_slot.max(0) as u32,
            },
        )
    }

    /// Clear my side's `window_slot` (unlocks the referenced inventory slot).
    #[func]
    fn send_trade_retrieve_item(&mut self, window_slot: i64) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::TradeRetrieveItem {
                window_slot: window_slot.clamp(0, 255) as u8,
            },
        )
    }

    /// Absolute per-tier coin offer.
    #[func]
    fn send_trade_offer_coins(
        &mut self,
        platinum: i64,
        gold: i64,
        silver: i64,
        copper: i64,
    ) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::TradeOfferCoins {
                coins: protocol::world::Coins {
                    platinum,
                    gold,
                    silver,
                    copper,
                },
            },
        )
    }

    /// Press Trade. Both sides accepted commits in the same server tick.
    #[func]
    fn send_trade_accept(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::TradeAccept)
    }

    /// Close the window (also implied by range/death/zone/disconnect).
    #[func]
    fn send_trade_cancel(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::TradeCancel)
    }

    /// PD_W0024 — accept a quest so the server starts counting its objectives.
    /// Fire alongside the local QuestManager.add_quest (optimistic add); a
    /// `quest_rejected` reply means roll the add back. giver_id is a scaffold
    /// wire field with nothing to validate against yet — the bridge sends 0.
    #[func]
    fn send_accept_quest(&mut self, quest_id: GString) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::AcceptQuest {
                quest_id: quest_id.to_string(),
                giver_id: 0,
            },
        )
    }

    /// PD_W0024 — drop an active quest server-side (progress is forgotten;
    /// re-accepting starts from zero). Pair to the journal's abandon action.
    #[func]
    fn send_abandon_quest(&mut self, quest_id: GString) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::AbandonQuest {
                quest_id: quest_id.to_string(),
            },
        )
    }

    /// PD_W0023 — dev-only (server PD_DEV_CMDS gate): ask the server to spawn a
    /// REAL world mob near this player. Backs the Test Panel spawn buttons in
    /// launcher mode, so dev-spawned monsters get server combat / XP / loot /
    /// corpse / quest kill credit like authored camp mobs.
    #[func]
    fn send_dev_spawn_mob(
        &mut self,
        name: GString,
        level: i64,
        hp: f64,
        dmg: i64,
        speed: f64,
        aggro: f64,
    ) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::DevSpawnMob {
                name: name.to_string(),
                level: level.max(1) as u32,
                hp: hp as f32,
                dmg: dmg as i32,
                speed: speed as f32,
                aggro: aggro as f32,
            },
        )
    }

    /// Dev-only, gated and audited like `send_dev_spawn_mob`: remove every
    /// unowned enemy in this player's view from the SERVER (the Test Panel's
    /// "Despawn All Enemies"). The clients learn of it through the ordinary
    /// EntityDespawn.
    #[func]
    fn send_dev_despawn_enemies(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::DevDespawnEnemies)
    }

    /// Use an active skill by name (client-authority audit item 6). A damage
    /// skill names its target; a SELF skill passes 0. The server owns the
    /// stamina, the cooldown, the swing and the effect, and answers a
    /// refusal with `skill_fail`.
    #[func]
    fn send_use_skill(&mut self, skill_name: GString, target_id: i64) -> bool {
        let target = if target_id == 0 {
            None
        } else {
            Some(target_id as u64)
        };
        let msg = ClientWorldMsg::UseSkill {
            skill_name: skill_name.to_string(),
            target_id: target,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Stop the song being sung (the Bard song rework): the server pulses
    /// the song, so ending it is a message, not another sing.
    #[func]
    fn send_stop_song(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::StopSong)
    }

    /// PD_W0035 — open or shut a door, by its number. The server checks the
    /// reach, the life and the doorway, and answers with a `door_state` or a
    /// line of chat that says why not.
    #[func]
    fn send_use_door(&mut self, door: i64, open: bool) -> bool {
        // No such door, no message (door 0 would be worked instead).
        let Ok(door) = u16::try_from(door) else {
            return false;
        };
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::UseDoor { door, open })
    }

    /// PD_W0036 — go aboard a vehicle (vehicles): `seat` 255 for whichever
    /// place the server picks, 254 for its deck, or a seat's number (0 the
    /// helm); aboard that vehicle already, a move to another place on it. The
    /// server answers with `player_aboard` or a refusal line.
    #[func]
    fn send_board(&mut self, vehicle: i64, seat: i64) -> bool {
        // A seat outside the byte names no seat, and nothing is sent for it:
        // clamped, 256 and up would arrive as 255, which is "whichever the
        // server picks" (a review finding, 2026-12-15).
        let (Ok(vehicle), Ok(seat)) = (u64::try_from(vehicle), u8::try_from(seat)) else {
            return false;
        };
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::Board { vehicle, seat })
    }

    /// PD_W0036 — leave the vehicle you are aboard. The server lets it only
    /// where the vehicle is low over ground a body may stand on, and answers
    /// with a `teleport` and `player_aboard` (vehicle 0) or a refusal line.
    #[func]
    fn send_disembark(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::Disembark)
    }

    /// Consider an NPC (by its npcs.toml id; "" for none) or a mob (by
    /// entity id; 0 for none). The server answers with the con line.
    #[func]
    fn send_consider(&mut self, npc_id: GString, target_id: i64) -> bool {
        let npc = npc_id.to_string();
        let msg = ClientWorldMsg::Consider {
            npc_id: if npc.is_empty() { None } else { Some(npc) },
            target_id: if target_id == 0 {
                None
            } else {
                Some(target_id as u64)
            },
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Dev-only, gated and audited like `send_dev_spawn_mob`: set our own
    /// standing with one faction (the GM faction panel's slider).
    #[func]
    fn send_dev_set_faction(&mut self, faction_id: GString, standing: f64) -> bool {
        let msg = ClientWorldMsg::DevSetFaction {
            faction_id: faction_id.to_string(),
            standing: standing as f32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Dev-only, gated and audited like `send_dev_spawn_mob`: lift ourselves
    /// `height` metres and fall (the Test Panel's Fling buttons). The server
    /// ignores a height outside (0, 100] and a plain account's request.
    #[func]
    fn send_dev_fling(&mut self, height: f64) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::DevFling {
                height: height as f32,
            },
        )
    }

    /// The server-held spell bar (client-authority audit fix 5): begin
    /// memorizing `spell_name` into `gem` (0-based).
    #[func]
    fn send_memorize_start(&mut self, gem: i64, spell_name: GString) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::MemorizeStart {
                gem: gem.clamp(0, u8::MAX as i64) as u8,
                spell_name: spell_name.to_string(),
            },
        )
    }

    /// The memorize bar ran out here; the server decides whether it took.
    #[func]
    fn send_memorize_finish(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::MemorizeFinish)
    }

    /// Empty a gem.
    #[func]
    fn send_forget_spell(&mut self, gem: i64) -> bool {
        self.send_app(
            CHANNEL_SYSTEM,
            &ClientWorldMsg::ForgetSpell {
                gem: gem.clamp(0, u8::MAX as i64) as u8,
            },
        )
    }

    /// Offer this machine's bar once, for a character the server holds none for.
    #[func]
    fn send_seed_spell_gems(&mut self, gems: PackedStringArray) -> bool {
        let gems: Vec<String> = gems.to_vec().iter().map(|g| g.to_string()).collect();
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::SeedSpellGems { gems })
    }

    /// Track 6 — owning client respawned (local death-timer elapsed).
    /// Server resets conn.hp/mp/stamina to max and fans HealthUpdate /
    /// ManaUpdate / StaminaUpdate so peer RemotePlayer bars stand back
    /// up. Pair to send_death_broadcast.
    #[func]
    fn send_respawn(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::Respawn)
    }

    /// Bind your soul at your current location — this becomes where `Respawn`
    /// teleports you. Sent by the Soul Binder NPC's dialogue. The wire variant
    /// existed since PD_W0019 but had no sender here and no server handler, so
    /// binding was impossible; both halves landed with the respawn fix.
    #[func]
    fn send_bind_at_current_location(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::BindAtCurrentLocation)
    }

    /// Track 6 sub-task 3 — client tells the server its current total
    /// armor class. Server applies AC/(AC+100) reduction to incoming
    /// damage in tick step 4h.
    #[func]
    fn send_equip_update(&mut self, armor: i64) -> bool {
        let msg = ClientWorldMsg::EquipUpdate {
            armor: armor as i32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 6 sub-task 3 — dev /pvp toggle. Both attacker and target
    /// must have this on for `combat::can_attack` to permit PvP damage.
    #[func]
    fn send_pvp_toggle(&mut self, on: bool) -> bool {
        let msg = ClientWorldMsg::PvpToggle { on };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0014 — per-player /autosplit toggle. See the `Net` autoload's
    /// `broadcast_autosplit`. Coin the player loots splits to the nearby
    /// group (on) or stays with them (off).
    #[func]
    fn send_autosplit(&mut self, on: bool) -> bool {
        let msg = ClientWorldMsg::SetAutosplit { on };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0014 — leader sets the group's loot mode (0 = Round Robin,
    /// 1 = Free-for-all). Server validates leadership and re-fans the
    /// roster. See the `Net` autoload's `broadcast_set_group_loot_mode`.
    #[func]
    fn send_set_group_loot_mode(&mut self, mode: i64) -> bool {
        let msg = ClientWorldMsg::SetGroupLootMode { mode: mode as u8 };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0014 — current leader hands leadership to `new_leader` (a
    /// member char_id). Server validates and re-fans the roster. See the
    /// `Net` autoload's `broadcast_pass_leadership`.
    #[func]
    fn send_pass_leadership(&mut self, new_leader: i64) -> bool {
        let msg = ClientWorldMsg::PassLeadership {
            new_leader: new_leader as u64,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 6 sub-task 3 dev intent — server-side self damage.
    /// Verifies server-driven HP fan-out without waiting on the
    /// CastSpell port. Mirror of send_heal_self.
    #[func]
    fn send_damage_self(&mut self, amount: i64) -> bool {
        let msg = ClientWorldMsg::DamageSelf {
            amount: amount as i32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 6 sub-task 3 dev intent — server-side self heal.
    /// Closes the heal regression for testing without needing the full
    /// CastSpell port. Will be removed (or gated to GM only) once the
    /// spell table lives server-side.
    #[func]
    fn send_heal_self(&mut self, amount: i64) -> bool {
        let msg = ClientWorldMsg::HealSelf {
            amount: amount as i32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Dev intent — credit exact per-tier coin stacks (Test Panel money
    /// buttons). Server-gated on PD_DEV_CMDS like heal_self / damage_self;
    /// the authoritative wallet comes back via `coins_update`.
    #[func]
    fn send_give_coins(&mut self, platinum: i64, gold: i64, silver: i64, copper: i64) -> bool {
        let msg = ClientWorldMsg::GiveCoins {
            platinum,
            gold,
            silver,
            copper,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0015 — Banker, slice 1. Deposit per-tier coin amounts from the
    /// carried wallet into the bank. Server fans `coins_update` (wallet) +
    /// `bank_snapshot` (bank), or `bank_rejected` on failure.
    #[func]
    fn send_bank_deposit(&mut self, platinum: i64, gold: i64, silver: i64, copper: i64) -> bool {
        let msg = ClientWorldMsg::BankDepositCoins {
            coins: Coins {
                platinum,
                gold,
                silver,
                copper,
            },
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0015 — Banker, slice 1. Withdraw per-tier coin amounts from the
    /// bank back to the carried wallet.
    #[func]
    fn send_bank_withdraw(&mut self, platinum: i64, gold: i64, silver: i64, copper: i64) -> bool {
        let msg = ClientWorldMsg::BankWithdrawCoins {
            coins: Coins {
                platinum,
                gold,
                silver,
                copper,
            },
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0015 — Banker, slice 1. Convert `qty` coins of `from_tier` into
    /// `to_tier` on the carried wallet (tiers 0 = copper … 3 = platinum).
    #[func]
    fn send_bank_exchange(&mut self, from_tier: i64, to_tier: i64, qty: i64) -> bool {
        let msg = ClientWorldMsg::BankExchange {
            from_tier: from_tier.clamp(0, 3) as u8,
            to_tier: to_tier.clamp(0, 3) as u8,
            qty: qty.max(0) as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0016 — Banker, slice 2. Quick-transfer (deposit) the whole stack at
    /// (src_location, src_slot) into the personal (shared=false) or shared
    /// (shared=true) item vault.
    #[func]
    fn send_bank_store_item(&mut self, src_location: GString, src_slot: i64, shared: bool) -> bool {
        let msg = ClientWorldMsg::BankStoreItem {
            src_location: src_location.to_string(),
            src_slot: src_slot.max(0) as u32,
            shared,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0016 — Banker, slice 2. Quick-transfer (withdraw) the whole stack at
    /// `vault_slot` back into inventory (`shared` selects which vault). Since
    /// PD_W0032 `inner_slot` >= 0 names an inner slot of the bag banked in
    /// `vault_slot`; pass -1 for the vault slot itself.
    #[func]
    fn send_bank_withdraw_item(&mut self, shared: bool, vault_slot: i64, inner_slot: i64) -> bool {
        // A slot that is not one (a missed lookup's -1) sends nothing: clamped
        // to 0 it would act on the vault's first slot.
        let Ok(vault_slot) = u32::try_from(vault_slot) else {
            return false;
        };
        let msg = ClientWorldMsg::BankWithdrawItem {
            shared,
            vault_slot,
            inner_slot: u32::try_from(inner_slot).ok(),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0032 — one click on a vault cell in the cursor grammar: `to_cursor`
    /// lifts the cell into the hand, otherwise what the hand holds is placed
    /// into it (move, capped merge or swap, the server decides which).
    /// `inner_slot` as for `send_bank_withdraw_item`.
    #[func]
    fn send_bank_move_item(
        &mut self,
        shared: bool,
        vault_slot: i64,
        inner_slot: i64,
        to_cursor: bool,
    ) -> bool {
        // As above: no slot, no message (slot 0 would be swapped instead).
        let Ok(vault_slot) = u32::try_from(vault_slot) else {
            return false;
        };
        let msg = ClientWorldMsg::BankMoveItem {
            shared,
            vault_slot,
            inner_slot: u32::try_from(inner_slot).ok(),
            to_cursor,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 4 sub-task 2 — owning client tells the server it started
    /// casting a spell. Server relays as ServerWorldMsg::CastStart to
    /// in_world peers so they can render a cast bar.
    #[func]
    fn send_cast_start_broadcast(&mut self, spell_name: GString, duration: f32) -> bool {
        let msg = ClientWorldMsg::CastStartBroadcast {
            spell_name: spell_name.to_string(),
            duration,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    #[func]
    fn send_cast_complete_broadcast(&mut self, spell_name: GString) -> bool {
        let msg = ClientWorldMsg::CastCompleteBroadcast {
            spell_name: spell_name.to_string(),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    #[func]
    fn send_cast_fail_broadcast(&mut self, reason: GString) -> bool {
        let msg = ClientWorldMsg::CastFailBroadcast {
            reason: reason.to_string(),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 4 sub-task 3 — full buff snapshot. `names` and `durations`
    /// must be the same length; extra entries in either are silently
    /// truncated to the shorter. Empty inputs mean "no active buffs".
    /// Track 4 sub-task 4 combat broadcasts. `dmg_type` is the u8
    /// discriminant of protocol::world::DamageType (clamped to the
    /// known range; out-of-range falls back to Physical).
    #[func]
    fn send_hit_broadcast(&mut self, target: i64, amount: i64, crit: bool, dmg_type: i64) -> bool {
        let msg = ClientWorldMsg::HitBroadcast {
            target: target as u64,
            amount: amount as i32,
            crit,
            dmg_type: damage_type_from_u8(dmg_type as u8),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    #[func]
    fn send_miss_broadcast(&mut self, target: i64) -> bool {
        let msg = ClientWorldMsg::MissBroadcast {
            target: target as u64,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    #[func]
    fn send_evade_broadcast(&mut self, target: i64) -> bool {
        let msg = ClientWorldMsg::EvadeBroadcast {
            target: target as u64,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 4 sub-task 5 — dying client signals HP-zero. Server relays
    /// as ServerWorldMsg::EntityDied to in_world peers.
    #[func]
    fn send_death_broadcast(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::DeathBroadcast)
    }

    /// Track 6 sub-task 2 — player → server attack intent against a
    /// specific entity. Carries the equipped weapon's resource path
    /// (empty string for bare-handed) and a main-hand vs offhand flag;
    /// the server runs the damage formula. Server validates target
    /// liveness + range, broadcasts Hit/Miss + HealthUpdate (+
    /// EntityDied on kill).
    #[func]
    fn send_attack(
        &mut self,
        target_id: i64,
        weapon_path: GString,
        is_offhand: bool,
        dmg_type: i64,
    ) -> bool {
        let msg = ClientWorldMsg::Attack {
            target_id: target_id as u64,
            weapon_path: weapon_path.to_string(),
            is_offhand,
            dmg_type: damage_type_from_u8(dmg_type as u8),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 22.H — peer target broadcast. Server fans EntityTarget
    /// to AOI peers so the target-of-target HUD frame can resolve
    /// what tracked remote players are attacking. `target_id == 0`
    /// (or negative) encodes "no target" (None on the wire).
    #[func]
    fn send_set_target(&mut self, target_id: i64) -> bool {
        let opt = if target_id <= 0 {
            None
        } else {
            Some(target_id as u64)
        };
        let msg = ClientWorldMsg::SetTarget { target_id: opt };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 6 sub-task 5 — group intents. The server's intent sweep
    /// resolves names against the connections map (NOCASE), so the
    /// inviter doesn't need the target's char_id. Accept carries the
    /// inviter's char_id so the server can match against the pending
    /// invite map.
    #[func]
    fn send_group_invite(&mut self, name: GString) -> bool {
        let msg = ClientWorldMsg::GroupInvite {
            name: name.to_string(),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    #[func]
    fn send_group_accept_invite(&mut self, from: i64) -> bool {
        let msg = ClientWorldMsg::GroupAcceptInvite { from: from as u64 };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    #[func]
    fn send_group_leave(&mut self) -> bool {
        self.send_app(CHANNEL_SYSTEM, &ClientWorldMsg::GroupLeave)
    }

    #[func]
    fn send_group_kick(&mut self, name: GString) -> bool {
        let msg = ClientWorldMsg::GroupKick {
            name: name.to_string(),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 6 sub-task 3b — player → server cast intent. Carries the
    /// canonical spell_name (key into the server's spells.toml) and
    /// the chosen target id. `target_id = 0` encodes "no target" for
    /// SELF / NONE spells; ENEMY / AOE require a non-zero id.
    /// Server validates mana cost / target / range and applies
    /// authoritative damage or heal, fanning HealthUpdate +
    /// ManaUpdate + (for enemy targets) Hit.
    #[func]
    fn send_cast_spell(&mut self, spell_name: GString, target_id: i64) -> bool {
        let target = if target_id == 0 {
            None
        } else {
            Some(target_id as u64)
        };
        let msg = ClientWorldMsg::CastSpell {
            spell_name: spell_name.to_string(),
            target_id: target,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 5 sub-task 4 — player → server intent to claim one slot
    /// of a server-owned loot bag. Server validates range + slot
    /// bounds, sends LootGranted privately on success and re-broadcasts
    /// the bag's snapshot to all in_world peers.
    #[func]
    fn send_loot_item(&mut self, bag_id: i64, slot: i64) -> bool {
        let msg = ClientWorldMsg::LootItem {
            bag_id: bag_id as u64,
            slot: slot as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// "Take everything in this bag" intent. Acts like one LootItem
    /// per remaining slot. Bag despawns when emptied.
    #[func]
    fn send_loot_all(&mut self, bag_id: i64) -> bool {
        let msg = ClientWorldMsg::LootAll {
            bag_id: bag_id as u64,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0027 — ground pickup: take the bag's only item stack onto the
    /// cursor slot. The server refuses multi-stack / coined bags, occupied
    /// cursors, and everything the loot window would refuse.
    #[func]
    fn send_loot_to_cursor(&mut self, bag_id: i64) -> bool {
        let msg = ClientWorldMsg::LootToCursor {
            bag_id: bag_id as u64,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// PD_W0022 — the dead player's response to a resurrection offer on their
    /// corpse. `accept = false` declines.
    #[func]
    fn send_resurrect_accept(&mut self, corpse_id: i64, accept: bool) -> bool {
        let msg = ClientWorldMsg::ResurrectAccept {
            corpse_id: corpse_id as u64,
            accept,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 13.2 — player requests a slot-to-slot inventory move.
    /// `src_location` / `dst_location` are `"base"` for 13.2;
    /// `"bag_<i>"` and `"equip"` are reserved for 13.2.b / 13.3.
    /// Server validates and fans `InventoryDelta` per affected slot.
    #[func]
    fn send_move_item(
        &mut self,
        src_location: GString,
        src_slot: i64,
        dst_location: GString,
        dst_slot: i64,
    ) -> bool {
        let msg = ClientWorldMsg::MoveItem {
            src_location: src_location.to_string(),
            src_slot: src_slot.max(0) as u32,
            dst_location: dst_location.to_string(),
            dst_slot: dst_slot.max(0) as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 13.2.b — split `count` items off the src stack into
    /// `dst`. Both locations are `"base"` for now. Dst must be
    /// empty or hold the same item_path (merge); on different items
    /// the server rejects.
    #[func]
    fn send_split_stack(
        &mut self,
        src_location: GString,
        src_slot: i64,
        dst_location: GString,
        dst_slot: i64,
        count: i64,
    ) -> bool {
        let msg = ClientWorldMsg::SplitStack {
            src_location: src_location.to_string(),
            src_slot: src_slot.max(0) as u32,
            dst_location: dst_location.to_string(),
            dst_slot: dst_slot.max(0) as u32,
            count: count.max(0) as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 13.2.b — drop `count` of the entry at `(location, slot)`
    /// at the player's feet. `count <= 0` drops the whole stack.
    /// Server spawns a server-owned LootBag at the caster's pos
    /// (FFA — any nearby player can pick it up).
    #[func]
    fn send_drop_item(&mut self, location: GString, slot: i64, count: i64) -> bool {
        let msg = ClientWorldMsg::DropItem {
            location: location.to_string(),
            slot: slot.max(0) as u32,
            count: count.max(0) as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 15.1 — destroy `count` of the entry at (location, slot)
    /// outright. `count <= 0` destroys the whole stack. No loot bag
    /// is spawned (distinct from `send_drop_item`).
    #[func]
    fn send_destroy_item(&mut self, location: GString, slot: i64, count: i64) -> bool {
        let msg = ClientWorldMsg::DestroyItem {
            location: location.to_string(),
            slot: slot.max(0) as u32,
            count: count.max(0) as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 15.2 — consume one unit of the entry at (location, slot).
    /// Server validates the item is a consumable, decrements one,
    /// fans `InventoryDelta`, and applies the heal / food / drink
    /// effect through the existing buff + resource pipeline. The
    /// GDScript caller uses the same string `location` shape as
    /// `send_move_item` / `send_sell_item`.
    #[func]
    fn send_use_consumable(&mut self, location: GString, slot: i64) -> bool {
        let loc = location.to_string();
        let slot_u8 = slot.clamp(0, u8::MAX as i64) as u8;
        let slot_ref = if loc == "base" {
            protocol::world::SlotRef::BaseSlot { idx: slot_u8 }
        } else if loc == "cursor" {
            protocol::world::SlotRef::Cursor
        } else if let Some(rest) = loc.strip_prefix("bag_") {
            let base: u8 = match rest.parse() {
                Ok(v) => v,
                Err(_) => return false,
            };
            protocol::world::SlotRef::BagSlot {
                base,
                slot: slot_u8,
            }
        } else {
            return false;
        };
        let msg = ClientWorldMsg::UseConsumable { slot: slot_ref };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 13.3 — equip the item at (src_location, src_slot) into
    /// paperdoll slot `equip_slot`. equip_slot indexes match
    /// `protocol::world::EquipSlot` (weapon=0, offhand=1, head=2,
    /// chest=3, legs=4, feet=5, hands=6, ring=7, neck=8).
    #[func]
    fn send_equip_item(&mut self, src_location: GString, src_slot: i64, equip_slot: i64) -> bool {
        let msg = ClientWorldMsg::EquipItem {
            src_location: src_location.to_string(),
            src_slot: src_slot.max(0) as u32,
            equip_slot: equip_slot.clamp(0, u8::MAX as i64) as u8,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 13.3 — unequip paperdoll slot `equip_slot` into
    /// (dst_location, dst_slot). Swap on dst-occupied.
    #[func]
    fn send_unequip_item(&mut self, equip_slot: i64, dst_location: GString, dst_slot: i64) -> bool {
        let msg = ClientWorldMsg::UnequipItem {
            equip_slot: equip_slot.clamp(0, u8::MAX as i64) as u8,
            dst_location: dst_location.to_string(),
            dst_slot: dst_slot.max(0) as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 14 follow-up — vendor purchase intent. `vendor_id` is
    /// informational on the server today (no NPCs yet); price /
    /// coin balance / inventory cap are enforced from the
    /// item registry. `qty` of 0 is rejected by the server.
    #[func]
    fn send_buy_item(&mut self, vendor_id: i64, item_name: GString, qty: i64) -> bool {
        let msg = ClientWorldMsg::BuyItem {
            vendor_id: vendor_id as u64,
            item_name: item_name.to_string(),
            qty: qty.max(0) as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 14 follow-up — vendor sell intent. `location` is one of
    /// "base", "bag_<i>" or "cursor" (the held stack, PD_W0029); equip
    /// slots reject server-side. The GDScript caller uses the same string
    /// `location` it'd use for `send_move_item`, so the vendor UI never has
    /// to mint a typed SlotRef.
    #[func]
    fn send_sell_item(&mut self, location: GString, slot: i64, qty: i64) -> bool {
        let loc = location.to_string();
        let slot_u8 = slot.clamp(0, u8::MAX as i64) as u8;
        let slot_ref = if loc == "base" {
            protocol::world::SlotRef::BaseSlot { idx: slot_u8 }
        } else if loc == "cursor" {
            protocol::world::SlotRef::Cursor
        } else if let Some(rest) = loc.strip_prefix("bag_") {
            let base: u8 = match rest.parse() {
                Ok(v) => v,
                Err(_) => return false,
            };
            protocol::world::SlotRef::BagSlot {
                base,
                slot: slot_u8,
            }
        } else {
            return false;
        };
        let msg = ClientWorldMsg::SellItem {
            slot: slot_ref,
            qty: qty.max(0) as u32,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 15.2 follow-up — server-side GM command. The whole line
    /// (e.g. "give Crude Ale 3") rides the wire as a single string;
    /// the server parses it. Used by the client `/give` chat command
    /// in launcher mode so items appear in the server's inventory
    /// (matching client UI state) instead of being client-only.
    #[func]
    fn send_gm_command(&mut self, line: GString) -> bool {
        let msg = ClientWorldMsg::GmCommand {
            line: line.to_string(),
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    /// Track 12 Piece A — player issues a command to their pet.
    /// `command` is one of `protocol::world::pet_command::*` (Attack=2,
    /// Back=3 are the MVP set; Follow=0 aliases to Back today).
    /// `target_id` is required for ATTACK (enemy id); pass 0 for
    /// commands that don't carry a target. The wire-side
    /// representation is `Option<EntityId>`; 0 is mapped to `None`
    /// so the GDScript caller doesn't need to know about nullables.
    #[func]
    fn send_pet_command(&mut self, command: i64, target_id: i64) -> bool {
        let target = if target_id > 0 {
            Some(target_id as u64)
        } else {
            None
        };
        let msg = ClientWorldMsg::PetCommand {
            command: command as u8,
            target_id: target,
        };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }

    #[func]
    fn send_buff_snapshot_broadcast(
        &mut self,
        names: PackedStringArray,
        durations: PackedFloat32Array,
    ) -> bool {
        let names_vec: Vec<GString> = names.to_vec();
        let durations_vec: Vec<f32> = durations.to_vec();
        let n = names_vec.len().min(durations_vec.len());
        let mut buffs: Vec<(String, f32)> = Vec::with_capacity(n);
        for i in 0..n {
            buffs.push((names_vec[i].to_string(), durations_vec[i]));
        }
        let msg = ClientWorldMsg::BuffSnapshotBroadcast { buffs };
        self.send_app(CHANNEL_SYSTEM, &msg)
    }
}

/// Pending side-effects from a single `tick_renet` call. We collect these
/// inside the `&mut self.client` borrow and emit them after, so signal
/// handlers can re-enter our own methods without violating borrow rules.
#[derive(Default)]
struct Pending {
    transport_connected: bool,
    transport_disconnected: Option<String>,
    incoming: Vec<Incoming>,
}

enum Incoming {
    ConnectOk {
        player_id: i64,
        name: String,
        race: String,
        class: String,
        level: u32,
        is_gm: bool,
    },
    Heartbeat,
    Kick {
        reason: String,
        code: String,
        /// Seconds until a relogin is accepted, or -1 when the kick sent none.
        retry_after_secs: i64,
    },
    Position {
        id: i64,
        pos: WireVec3,
        vel: WireVec3,
        yaw: f32,
        sequence: u32,
    },
    EntitySpawn {
        id: i64,
        name: String,
        race: String,
        class: String,
        level: u32,
        pos: WireVec3,
        yaw: f32,
    },
    EntityDespawn {
        id: i64,
    },
    HealthUpdate {
        id: i64,
        hp: f32,
        max_hp: f32,
    },
    ManaUpdate {
        id: i64,
        mp: f32,
        max_mp: f32,
    },
    StaminaUpdate {
        id: i64,
        stamina: f32,
        max: f32,
    },
    CastStart {
        caster: i64,
        spell_name: String,
        duration: f32,
    },
    CastComplete {
        caster: i64,
        spell_name: String,
    },
    CastFail {
        caster: i64,
        reason: String,
    },
    BuffSnapshot {
        target: i64,
        buffs: Vec<(String, f32)>,
    },
    Hit {
        attacker: i64,
        target: i64,
        amount: i32,
        crit: bool,
        dmg_type: u8,
    },
    ProcTriggered {
        attacker: i64,
        target: i64,
        proc_name: String,
        amount: i32,
        crit: bool,
        dmg_type: u8,
    },
    // ── PD_W0028 — the trade window. ──
    TradeOpened {
        partner_id: i64,
        partner_name: String,
    },
    TradeOfferUpdate {
        mine: bool,
        slots: Vec<(String, u32)>,
        platinum: i64,
        gold: i64,
        silver: i64,
        copper: i64,
    },
    TradeAcceptState {
        you: bool,
        them: bool,
    },
    TradeClosed {
        committed: bool,
        reason: String,
    },
    Miss {
        attacker: i64,
        target: i64,
    },
    Evade {
        attacker: i64,
        target: i64,
    },
    EntityDied {
        id: i64,
    },
    EnemySpawn {
        id: i64,
        mob_name: String,
        level: u32,
        max_hp: f32,
        hp: f32,
        pos: WireVec3,
        yaw: f32,
        replaces: Option<i64>,
    },
    EntityTarget {
        id: i64,
        target: Option<i64>,
    },
    PetSpawn {
        id: i64,
        owner: i64,
        pet_name: String,
        level: u32,
        max_hp: f32,
        hp: f32,
        pos: WireVec3,
        yaw: f32,
        replaces: Option<i64>,
    },
    InventorySnapshot {
        entries: Vec<(String, u32, String, u32)>,
    },
    InventoryDelta {
        location: String,
        slot: u32,
        item_path: Option<String>,
        count: u32,
    },
    LootBagSpawn {
        bag_id: i64,
        pos: WireVec3,
        items: Vec<(String, u32)>,
        coin_platinum: i64,
        coin_gold: i64,
        coin_silver: i64,
        coin_copper: i64,
        creature_name: String,
    },
    CorpseSpawn {
        corpse_id: i64,
        owner_id: i64,
        owner_name: String,
        pos: WireVec3,
    },
    CorpseContents {
        corpse_id: i64,
        items: Vec<(String, u32)>,
        coin_platinum: i64,
        coin_gold: i64,
        coin_silver: i64,
        coin_copper: i64,
    },
    ResurrectOffer {
        corpse_id: i64,
        caster_name: String,
        xp_percent: i64,
    },
    Teleport {
        pos: WireVec3,
    },
    TimeOfDay {
        hour: f32,
    },
    HungerUpdate {
        hunger_secs: f32,
        thirst_secs: f32,
        cap_secs: f32,
        drain_per_sec: f32,
    },
    PlayerJumped {
        id: i64,
    },
    SpellGems {
        gems: Vec<String>,
        seeded: bool,
    },
    SkillFail {
        skill_name: String,
        reason: String,
    },
    FactionUpdate {
        faction_id: String,
        name: String,
        standing: f32,
        level: u8,
    },
    AlignmentUpdate {
        score: f32,
    },
    LootGranted {
        item_path: String,
        count: u32,
    },
    LootRejected {
        reason: String,
    },
    GroupNotice {
        text: String,
    },
    XpGained {
        amount: i32,
        current: i32,
        to_next: i32,
    },
    KillCredit {
        mob_name: String,
    },
    QuestSnapshot {
        active: Vec<(String, Vec<i32>)>,
        completed: Vec<String>,
    },
    QuestProgress {
        quest_id: String,
        objective_index: u32,
        count: i32,
    },
    QuestRejected {
        quest_id: String,
        reason: String,
        rollback: bool,
    },
    QuestCompleted {
        quest_id: String,
    },
    LevelUp {
        new_level: u32,
        xp: i32,
        xp_to_next: i32,
    },
    CoinsUpdate {
        platinum: i64,
        gold: i64,
        silver: i64,
        copper: i64,
    },
    BankSnapshot {
        platinum: i64,
        gold: i64,
        silver: i64,
        copper: i64,
    },
    BankRejected {
        reason: String,
    },
    BankItemSnapshot {
        shared: bool,
        entries: Vec<(u32, String, u32)>,
        bag_entries: Vec<(u32, u32, String, u32)>,
    },
    GroupInvited {
        from_id: i64,
        from_name: String,
    },
    GroupRoster {
        group_id: i64,
        leader_id: i64,
        member_ids: Vec<i64>,
        member_names: Vec<String>,
        member_levels: Vec<i32>,
        member_classes: Vec<String>,
        loot_mode: u8,
    },
    DamageShieldTrigger {
        defender: i64,
        attacker: i64,
        amount: i32,
        shield_name: String,
    },
    SkillProgressUpdate {
        kind: u8,
        key: String,
        new_score: u32,
    },
    SkillProgressSnapshot {
        weapon: Vec<(String, u32)>,
        armor: Vec<(String, u32)>,
        casting: Vec<(String, u32)>,
        utility: Vec<(String, u32)>,
    },
    BreathUpdate {
        air_secs: f32,
        full_secs: f32,
    },
    PlayerPose {
        id: i64,
        pose: &'static str,
    },
    DoorState {
        door: i64,
        open: bool,
    },
    DoorStates {
        open: Vec<i32>,
    },
    VehicleSpawn {
        id: i64,
        kind: String,
        owner: i64,
        pos: WireVec3,
        yaw: f32,
    },
    VehiclePosition {
        id: i64,
        pos: WireVec3,
        yaw: f32,
        sequence: u32,
        driver_ack: u32,
    },
    PlayerAboard {
        id: i64,
        vehicle: i64,
        seat: u8,
        deck_pos: WireVec3,
        deck_yaw: f32,
    },
    PassengerPosition {
        id: i64,
        vehicle: i64,
        deck_pos: WireVec3,
        deck_yaw: f32,
        sequence: u32,
    },
    ChatMessage {
        speaker: String,
        channel: i64,
        text: String,
        lang: String,
    },
    InspectResult {
        target_char_id: i64,
        target_name: String,
        slots: Vec<(u8, String)>,
    },
    CampUpdate {
        remaining_secs: i64,
        active: bool,
    },
    Raw {
        channel: u8,
        bytes: Vec<u8>,
    },
}

impl NetClient {
    fn send_app(&mut self, channel: u8, msg: &ClientWorldMsg) -> bool {
        let Some(client) = self.client.as_mut() else {
            return false;
        };
        if !client.is_connected() {
            return false;
        }
        let bytes = match bincode::serde::encode_to_vec(msg, bincode_cfg()) {
            Ok(b) => b,
            Err(e) => {
                godot_error!("[gdext_net] encode ClientWorldMsg: {e}");
                return false;
            }
        };
        client.send_message(channel, bytes);
        true
    }

    fn tick_renet(&mut self, dt: Duration) -> Pending {
        let mut p = Pending::default();
        let (Some(client), Some(transport)) = (self.client.as_mut(), self.transport.as_mut())
        else {
            return p;
        };

        client.update(dt);
        if let Err(e) = transport.update(dt, client) {
            p.transport_disconnected = Some(format!("transport: {e}"));
        }

        let now_connected = client.is_connected();
        if now_connected && !self.was_connected {
            p.transport_connected = true;
        } else if !now_connected && self.was_connected && p.transport_disconnected.is_none() {
            // Server-initiated drop or timeout: lift renet's reason if any.
            let r = client
                .disconnect_reason()
                .map(|r| format!("{r:?}"))
                .unwrap_or_else(|| "unknown".to_string());
            p.transport_disconnected = Some(r);
        }
        self.was_connected = now_connected;

        for &channel in &[CHANNEL_SYSTEM, CHANNEL_POSITION] {
            while let Some(bytes) = client.receive_message(channel) {
                let raw = bytes.to_vec();
                match decode_server(&raw) {
                    Some(msg) => p.incoming.push(classify(channel, msg, &raw)),
                    None => p.incoming.push(Incoming::Raw {
                        channel,
                        bytes: raw,
                    }),
                }
            }
        }

        if let Err(e) = transport.send_packets(client) {
            godot_error!("[gdext_net] send_packets: {e}");
        }
        p
    }

    fn fire(&mut self, p: Pending) {
        if p.transport_connected {
            self.base_mut().emit_signal("transport_connected", &[]);
        }
        if let Some(reason) = p.transport_disconnected {
            // Drop renet state so the caller can re-`connect_to_server` cleanly.
            self.client = None;
            self.transport = None;
            self.was_connected = false;
            let var = GString::from(reason.as_str()).to_variant();
            self.base_mut()
                .emit_signal("transport_disconnected", &[var]);
        }
        for ev in p.incoming {
            match ev {
                Incoming::ConnectOk {
                    player_id,
                    name,
                    race,
                    class,
                    level,
                    is_gm,
                } => {
                    self.base_mut().emit_signal(
                        "connect_ok",
                        &[
                            player_id.to_variant(),
                            GString::from(name.as_str()).to_variant(),
                            GString::from(race.as_str()).to_variant(),
                            GString::from(class.as_str()).to_variant(),
                            (level as i64).to_variant(),
                            is_gm.to_variant(),
                        ],
                    );
                }
                Incoming::Heartbeat => {
                    self.base_mut().emit_signal("heartbeat", &[]);
                }
                Incoming::Kick {
                    reason,
                    code,
                    retry_after_secs,
                } => {
                    if retry_after_secs >= 0 {
                        self.base_mut()
                            .emit_signal("kick_retry_after", &[retry_after_secs.to_variant()]);
                    }
                    self.base_mut().emit_signal(
                        "kicked",
                        &[
                            GString::from(reason.as_str()).to_variant(),
                            GString::from(code.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::Position {
                    id,
                    pos,
                    vel,
                    yaw,
                    sequence,
                } => {
                    self.base_mut().emit_signal(
                        "position",
                        &[
                            id.to_variant(),
                            Vector3::new(pos.x, pos.y, pos.z).to_variant(),
                            Vector3::new(vel.x, vel.y, vel.z).to_variant(),
                            yaw.to_variant(),
                            (sequence as i64).to_variant(),
                        ],
                    );
                }
                Incoming::EntitySpawn {
                    id,
                    name,
                    race,
                    class,
                    level,
                    pos,
                    yaw,
                } => {
                    self.base_mut().emit_signal(
                        "entity_spawn",
                        &[
                            id.to_variant(),
                            GString::from(name.as_str()).to_variant(),
                            GString::from(race.as_str()).to_variant(),
                            GString::from(class.as_str()).to_variant(),
                            (level as i64).to_variant(),
                            Vector3::new(pos.x, pos.y, pos.z).to_variant(),
                            yaw.to_variant(),
                        ],
                    );
                }
                Incoming::EntityDespawn { id } => {
                    self.base_mut()
                        .emit_signal("entity_despawn", &[id.to_variant()]);
                }
                Incoming::HealthUpdate { id, hp, max_hp } => {
                    self.base_mut().emit_signal(
                        "health_update",
                        &[id.to_variant(), hp.to_variant(), max_hp.to_variant()],
                    );
                }
                Incoming::ManaUpdate { id, mp, max_mp } => {
                    self.base_mut().emit_signal(
                        "mana_update",
                        &[id.to_variant(), mp.to_variant(), max_mp.to_variant()],
                    );
                }
                Incoming::StaminaUpdate { id, stamina, max } => {
                    self.base_mut().emit_signal(
                        "stamina_update",
                        &[id.to_variant(), stamina.to_variant(), max.to_variant()],
                    );
                }
                Incoming::CastStart {
                    caster,
                    spell_name,
                    duration,
                } => {
                    self.base_mut().emit_signal(
                        "cast_start",
                        &[
                            caster.to_variant(),
                            GString::from(spell_name.as_str()).to_variant(),
                            duration.to_variant(),
                        ],
                    );
                }
                Incoming::CastComplete { caster, spell_name } => {
                    self.base_mut().emit_signal(
                        "cast_complete",
                        &[
                            caster.to_variant(),
                            GString::from(spell_name.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::CastFail { caster, reason } => {
                    self.base_mut().emit_signal(
                        "cast_fail",
                        &[
                            caster.to_variant(),
                            GString::from(reason.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::Hit {
                    attacker,
                    target,
                    amount,
                    crit,
                    dmg_type,
                } => {
                    self.base_mut().emit_signal(
                        "hit",
                        &[
                            attacker.to_variant(),
                            target.to_variant(),
                            (amount as i64).to_variant(),
                            crit.to_variant(),
                            (dmg_type as i64).to_variant(),
                        ],
                    );
                }
                Incoming::TradeOpened {
                    partner_id,
                    partner_name,
                } => {
                    self.base_mut().emit_signal(
                        "trade_opened",
                        &[
                            partner_id.to_variant(),
                            GString::from(partner_name.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::TradeOfferUpdate {
                    mine,
                    slots,
                    platinum,
                    gold,
                    silver,
                    copper,
                } => {
                    let mut item_paths = PackedStringArray::new();
                    let mut counts = PackedInt32Array::new();
                    for (path, count) in slots {
                        item_paths.push(&GString::from(path.as_str()));
                        counts.push(count as i32);
                    }
                    self.base_mut().emit_signal(
                        "trade_offer_update",
                        &[
                            mine.to_variant(),
                            item_paths.to_variant(),
                            counts.to_variant(),
                            platinum.to_variant(),
                            gold.to_variant(),
                            silver.to_variant(),
                            copper.to_variant(),
                        ],
                    );
                }
                Incoming::TradeAcceptState { you, them } => {
                    self.base_mut()
                        .emit_signal("trade_accept_state", &[you.to_variant(), them.to_variant()]);
                }
                Incoming::TradeClosed { committed, reason } => {
                    self.base_mut().emit_signal(
                        "trade_closed",
                        &[
                            committed.to_variant(),
                            GString::from(reason.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::ProcTriggered {
                    attacker,
                    target,
                    proc_name,
                    amount,
                    crit,
                    dmg_type,
                } => {
                    self.base_mut().emit_signal(
                        "proc_triggered",
                        &[
                            attacker.to_variant(),
                            target.to_variant(),
                            GString::from(proc_name.as_str()).to_variant(),
                            (amount as i64).to_variant(),
                            crit.to_variant(),
                            (dmg_type as i64).to_variant(),
                        ],
                    );
                }
                Incoming::Miss { attacker, target } => {
                    self.base_mut()
                        .emit_signal("miss", &[attacker.to_variant(), target.to_variant()]);
                }
                Incoming::Evade { attacker, target } => {
                    self.base_mut()
                        .emit_signal("evade", &[attacker.to_variant(), target.to_variant()]);
                }
                Incoming::EntityDied { id } => {
                    self.base_mut()
                        .emit_signal("entity_died", &[id.to_variant()]);
                }
                Incoming::BuffSnapshot { target, buffs } => {
                    let mut names = PackedStringArray::new();
                    let mut durations = PackedFloat32Array::new();
                    for (n, d) in &buffs {
                        names.push(&GString::from(n.as_str()));
                        durations.push(*d);
                    }
                    self.base_mut().emit_signal(
                        "buff_snapshot",
                        &[
                            target.to_variant(),
                            names.to_variant(),
                            durations.to_variant(),
                        ],
                    );
                }
                Incoming::EnemySpawn {
                    id,
                    mob_name,
                    level,
                    max_hp,
                    hp,
                    pos,
                    yaw,
                    replaces,
                } => {
                    self.base_mut().emit_signal(
                        "enemy_spawn",
                        &[
                            id.to_variant(),
                            GString::from(mob_name.as_str()).to_variant(),
                            (level as i64).to_variant(),
                            max_hp.to_variant(),
                            hp.to_variant(),
                            Vector3::new(pos.x, pos.y, pos.z).to_variant(),
                            yaw.to_variant(),
                        ],
                    );
                    if let Some(old_id) = replaces {
                        self.base_mut().emit_signal(
                            "entity_replaced",
                            &[old_id.to_variant(), id.to_variant()],
                        );
                    }
                }
                Incoming::PetSpawn {
                    id,
                    owner,
                    pet_name,
                    level,
                    max_hp,
                    hp,
                    pos,
                    yaw,
                    replaces,
                } => {
                    self.base_mut().emit_signal(
                        "pet_spawn",
                        &[
                            id.to_variant(),
                            owner.to_variant(),
                            GString::from(pet_name.as_str()).to_variant(),
                            (level as i64).to_variant(),
                            max_hp.to_variant(),
                            hp.to_variant(),
                            Vector3::new(pos.x, pos.y, pos.z).to_variant(),
                            yaw.to_variant(),
                        ],
                    );
                    if let Some(old_id) = replaces {
                        self.base_mut().emit_signal(
                            "entity_replaced",
                            &[old_id.to_variant(), id.to_variant()],
                        );
                    }
                }
                Incoming::InventorySnapshot { entries } => {
                    let mut locations = PackedStringArray::new();
                    let mut slots = PackedInt32Array::new();
                    let mut item_paths = PackedStringArray::new();
                    let mut counts = PackedInt32Array::new();
                    for (loc, slot, path, count) in entries {
                        locations.push(&GString::from(loc.as_str()));
                        slots.push(slot as i32);
                        item_paths.push(&GString::from(path.as_str()));
                        counts.push(count as i32);
                    }
                    self.base_mut().emit_signal(
                        "inventory_snapshot",
                        &[
                            locations.to_variant(),
                            slots.to_variant(),
                            item_paths.to_variant(),
                            counts.to_variant(),
                        ],
                    );
                }
                Incoming::InventoryDelta {
                    location,
                    slot,
                    item_path,
                    count,
                } => {
                    let path_str = item_path.unwrap_or_default();
                    self.base_mut().emit_signal(
                        "inventory_delta",
                        &[
                            GString::from(location.as_str()).to_variant(),
                            (slot as i64).to_variant(),
                            GString::from(path_str.as_str()).to_variant(),
                            (count as i64).to_variant(),
                        ],
                    );
                }
                Incoming::EntityTarget { id, target } => {
                    // `target == None` encodes as 0 over the wire (see
                    // signal docs). Mint a non-collision sentinel because
                    // GDScript Variant doesn't carry an Option type.
                    let target_id = target.unwrap_or(0);
                    self.base_mut()
                        .emit_signal("entity_target", &[id.to_variant(), target_id.to_variant()]);
                }
                Incoming::LootBagSpawn {
                    bag_id,
                    pos,
                    items,
                    coin_platinum,
                    coin_gold,
                    coin_silver,
                    coin_copper,
                    creature_name,
                } => {
                    let mut paths = PackedStringArray::new();
                    let mut counts = PackedInt32Array::new();
                    for (path, count) in &items {
                        paths.push(&GString::from(path.as_str()));
                        counts.push(*count as i32);
                    }
                    self.base_mut().emit_signal(
                        "loot_bag_spawn",
                        &[
                            bag_id.to_variant(),
                            Vector3::new(pos.x, pos.y, pos.z).to_variant(),
                            paths.to_variant(),
                            counts.to_variant(),
                            coin_platinum.to_variant(),
                            coin_gold.to_variant(),
                            coin_silver.to_variant(),
                            coin_copper.to_variant(),
                            GString::from(creature_name.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::CorpseSpawn {
                    corpse_id,
                    owner_id,
                    owner_name,
                    pos,
                } => {
                    self.base_mut().emit_signal(
                        "corpse_spawn",
                        &[
                            corpse_id.to_variant(),
                            owner_id.to_variant(),
                            GString::from(owner_name.as_str()).to_variant(),
                            Vector3::new(pos.x, pos.y, pos.z).to_variant(),
                        ],
                    );
                }
                Incoming::CorpseContents {
                    corpse_id,
                    items,
                    coin_platinum,
                    coin_gold,
                    coin_silver,
                    coin_copper,
                } => {
                    let mut paths = PackedStringArray::new();
                    let mut counts = PackedInt32Array::new();
                    for (path, count) in &items {
                        paths.push(&GString::from(path.as_str()));
                        counts.push(*count as i32);
                    }
                    self.base_mut().emit_signal(
                        "corpse_contents",
                        &[
                            corpse_id.to_variant(),
                            paths.to_variant(),
                            counts.to_variant(),
                            coin_platinum.to_variant(),
                            coin_gold.to_variant(),
                            coin_silver.to_variant(),
                            coin_copper.to_variant(),
                        ],
                    );
                }
                Incoming::ResurrectOffer {
                    corpse_id,
                    caster_name,
                    xp_percent,
                } => {
                    self.base_mut().emit_signal(
                        "resurrect_offer",
                        &[
                            corpse_id.to_variant(),
                            GString::from(caster_name.as_str()).to_variant(),
                            xp_percent.to_variant(),
                        ],
                    );
                }
                Incoming::Teleport { pos } => {
                    self.base_mut().emit_signal(
                        "teleport",
                        &[Vector3::new(pos.x, pos.y, pos.z).to_variant()],
                    );
                }
                Incoming::TimeOfDay { hour } => {
                    self.base_mut()
                        .emit_signal("time_of_day", &[(hour as f64).to_variant()]);
                }
                Incoming::PlayerJumped { id } => {
                    self.base_mut()
                        .emit_signal("player_jumped", &[id.to_variant()]);
                }
                Incoming::SpellGems { gems, seeded } => {
                    let mut names = PackedStringArray::new();
                    for g in &gems {
                        names.push(&GString::from(g.as_str()));
                    }
                    self.base_mut()
                        .emit_signal("spell_gems", &[names.to_variant(), seeded.to_variant()]);
                }
                Incoming::SkillFail { skill_name, reason } => {
                    self.base_mut().emit_signal(
                        "skill_fail",
                        &[
                            GString::from(skill_name.as_str()).to_variant(),
                            GString::from(reason.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::FactionUpdate {
                    faction_id,
                    name,
                    standing,
                    level,
                } => {
                    self.base_mut().emit_signal(
                        "faction_update",
                        &[
                            GString::from(faction_id.as_str()).to_variant(),
                            GString::from(name.as_str()).to_variant(),
                            (standing as f64).to_variant(),
                            (level as i64).to_variant(),
                        ],
                    );
                }
                Incoming::AlignmentUpdate { score } => {
                    self.base_mut()
                        .emit_signal("alignment_update", &[(score as f64).to_variant()]);
                }
                Incoming::HungerUpdate {
                    hunger_secs,
                    thirst_secs,
                    cap_secs,
                    drain_per_sec,
                } => {
                    self.base_mut().emit_signal(
                        "hunger_update",
                        &[
                            (hunger_secs as f64).to_variant(),
                            (thirst_secs as f64).to_variant(),
                            (cap_secs as f64).to_variant(),
                            (drain_per_sec as f64).to_variant(),
                        ],
                    );
                }
                Incoming::LootGranted { item_path, count } => {
                    self.base_mut().emit_signal(
                        "loot_granted",
                        &[
                            GString::from(item_path.as_str()).to_variant(),
                            (count as i64).to_variant(),
                        ],
                    );
                }
                Incoming::LootRejected { reason } => {
                    self.base_mut().emit_signal(
                        "loot_rejected",
                        &[GString::from(reason.as_str()).to_variant()],
                    );
                }
                Incoming::GroupNotice { text } => {
                    self.base_mut()
                        .emit_signal("group_notice", &[GString::from(text.as_str()).to_variant()]);
                }
                Incoming::XpGained {
                    amount,
                    current,
                    to_next,
                } => {
                    self.base_mut().emit_signal(
                        "xp_gained",
                        &[
                            (amount as i64).to_variant(),
                            (current as i64).to_variant(),
                            (to_next as i64).to_variant(),
                        ],
                    );
                }
                Incoming::KillCredit { mob_name } => {
                    self.base_mut().emit_signal(
                        "kill_credit",
                        &[GString::from(mob_name.as_str()).to_variant()],
                    );
                }
                Incoming::QuestSnapshot { active, completed } => {
                    // Flatten the per-quest progress vectors into parallel
                    // arrays (signal args are flat Packed arrays): quest i's
                    // progress is the next objective_counts[i] values of
                    // progress_flat.
                    let mut active_ids = PackedStringArray::new();
                    let mut objective_counts = PackedInt32Array::new();
                    let mut progress_flat = PackedInt32Array::new();
                    for (id, progress) in &active {
                        active_ids.push(&GString::from(id.as_str()));
                        objective_counts.push(progress.len() as i32);
                        for p in progress {
                            progress_flat.push(*p);
                        }
                    }
                    let mut completed_ids = PackedStringArray::new();
                    for id in &completed {
                        completed_ids.push(&GString::from(id.as_str()));
                    }
                    self.base_mut().emit_signal(
                        "quest_snapshot",
                        &[
                            active_ids.to_variant(),
                            objective_counts.to_variant(),
                            progress_flat.to_variant(),
                            completed_ids.to_variant(),
                        ],
                    );
                }
                Incoming::QuestProgress {
                    quest_id,
                    objective_index,
                    count,
                } => {
                    self.base_mut().emit_signal(
                        "quest_progress",
                        &[
                            GString::from(quest_id.as_str()).to_variant(),
                            (objective_index as i64).to_variant(),
                            (count as i64).to_variant(),
                        ],
                    );
                }
                Incoming::QuestRejected {
                    quest_id,
                    reason,
                    rollback,
                } => {
                    self.base_mut().emit_signal(
                        "quest_rejected",
                        &[
                            GString::from(quest_id.as_str()).to_variant(),
                            GString::from(reason.as_str()).to_variant(),
                            rollback.to_variant(),
                        ],
                    );
                }
                Incoming::QuestCompleted { quest_id } => {
                    self.base_mut().emit_signal(
                        "quest_completed",
                        &[GString::from(quest_id.as_str()).to_variant()],
                    );
                }
                Incoming::LevelUp {
                    new_level,
                    xp,
                    xp_to_next,
                } => {
                    self.base_mut().emit_signal(
                        "level_up",
                        &[
                            (new_level as i64).to_variant(),
                            (xp as i64).to_variant(),
                            (xp_to_next as i64).to_variant(),
                        ],
                    );
                }
                Incoming::CoinsUpdate {
                    platinum,
                    gold,
                    silver,
                    copper,
                } => {
                    self.base_mut().emit_signal(
                        "coins_update",
                        &[
                            platinum.to_variant(),
                            gold.to_variant(),
                            silver.to_variant(),
                            copper.to_variant(),
                        ],
                    );
                }
                Incoming::BankSnapshot {
                    platinum,
                    gold,
                    silver,
                    copper,
                } => {
                    self.base_mut().emit_signal(
                        "bank_snapshot",
                        &[
                            platinum.to_variant(),
                            gold.to_variant(),
                            silver.to_variant(),
                            copper.to_variant(),
                        ],
                    );
                }
                Incoming::BankRejected { reason } => {
                    self.base_mut().emit_signal(
                        "bank_rejected",
                        &[GString::from(reason.as_str()).to_variant()],
                    );
                }
                Incoming::BankItemSnapshot {
                    shared,
                    entries,
                    bag_entries,
                } => {
                    let mut slots = PackedInt32Array::new();
                    let mut item_paths = PackedStringArray::new();
                    let mut counts = PackedInt32Array::new();
                    for (slot, path, count) in entries {
                        slots.push(slot as i32);
                        item_paths.push(&GString::from(path.as_str()));
                        counts.push(count as i32);
                    }
                    let mut bag_slots = PackedInt32Array::new();
                    let mut bag_inner_slots = PackedInt32Array::new();
                    let mut bag_item_paths = PackedStringArray::new();
                    let mut bag_counts = PackedInt32Array::new();
                    for (vault_slot, inner_slot, path, count) in bag_entries {
                        bag_slots.push(vault_slot as i32);
                        bag_inner_slots.push(inner_slot as i32);
                        bag_item_paths.push(&GString::from(path.as_str()));
                        bag_counts.push(count as i32);
                    }
                    self.base_mut().emit_signal(
                        "bank_item_snapshot",
                        &[
                            shared.to_variant(),
                            slots.to_variant(),
                            item_paths.to_variant(),
                            counts.to_variant(),
                            bag_slots.to_variant(),
                            bag_inner_slots.to_variant(),
                            bag_item_paths.to_variant(),
                            bag_counts.to_variant(),
                        ],
                    );
                }
                Incoming::GroupInvited { from_id, from_name } => {
                    self.base_mut().emit_signal(
                        "group_invited",
                        &[
                            from_id.to_variant(),
                            GString::from(from_name.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::GroupRoster {
                    group_id,
                    leader_id,
                    member_ids,
                    member_names,
                    member_levels,
                    member_classes,
                    loot_mode,
                } => {
                    let mut ids_arr = PackedInt64Array::new();
                    ids_arr.resize(member_ids.len());
                    for (i, v) in member_ids.iter().enumerate() {
                        ids_arr[i] = *v;
                    }
                    let mut names_arr = PackedStringArray::new();
                    names_arr.resize(member_names.len());
                    for (i, n) in member_names.iter().enumerate() {
                        names_arr[i] = GString::from(n.as_str());
                    }
                    let mut levels_arr = PackedInt32Array::new();
                    levels_arr.resize(member_levels.len());
                    for (i, v) in member_levels.iter().enumerate() {
                        levels_arr[i] = *v;
                    }
                    let mut classes_arr = PackedStringArray::new();
                    classes_arr.resize(member_classes.len());
                    for (i, c) in member_classes.iter().enumerate() {
                        classes_arr[i] = GString::from(c.as_str());
                    }
                    self.base_mut().emit_signal(
                        "group_roster",
                        &[
                            group_id.to_variant(),
                            leader_id.to_variant(),
                            ids_arr.to_variant(),
                            names_arr.to_variant(),
                            (loot_mode as i64).to_variant(),
                            levels_arr.to_variant(),
                            classes_arr.to_variant(),
                        ],
                    );
                }
                Incoming::DamageShieldTrigger {
                    defender,
                    attacker,
                    amount,
                    shield_name,
                } => {
                    self.base_mut().emit_signal(
                        "damage_shield_trigger",
                        &[
                            defender.to_variant(),
                            attacker.to_variant(),
                            amount.to_variant(),
                            GString::from(shield_name.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::SkillProgressUpdate {
                    kind,
                    key,
                    new_score,
                } => {
                    self.base_mut().emit_signal(
                        "skill_progress_update",
                        &[
                            (kind as i64).to_variant(),
                            GString::from(key.as_str()).to_variant(),
                            (new_score as i32).to_variant(),
                        ],
                    );
                }
                Incoming::BreathUpdate {
                    air_secs,
                    full_secs,
                } => {
                    self.base_mut().emit_signal(
                        "breath_update",
                        &[
                            (air_secs as f64).to_variant(),
                            (full_secs as f64).to_variant(),
                        ],
                    );
                }
                Incoming::PlayerPose { id, pose } => {
                    self.base_mut().emit_signal(
                        "player_pose",
                        &[id.to_variant(), GString::from(pose).to_variant()],
                    );
                }
                Incoming::DoorState { door, open } => {
                    self.base_mut()
                        .emit_signal("door_state", &[door.to_variant(), open.to_variant()]);
                }
                Incoming::DoorStates { open } => {
                    self.base_mut().emit_signal(
                        "door_states",
                        &[PackedInt32Array::from(open.as_slice()).to_variant()],
                    );
                }
                Incoming::VehicleSpawn {
                    id,
                    kind,
                    owner,
                    pos,
                    yaw,
                } => {
                    self.base_mut().emit_signal(
                        "vehicle_spawn",
                        &[
                            id.to_variant(),
                            GString::from(kind.as_str()).to_variant(),
                            owner.to_variant(),
                            Vector3::new(pos.x, pos.y, pos.z).to_variant(),
                            yaw.to_variant(),
                        ],
                    );
                }
                Incoming::VehiclePosition {
                    id,
                    pos,
                    yaw,
                    sequence,
                    driver_ack,
                } => {
                    self.base_mut().emit_signal(
                        "vehicle_position",
                        &[
                            id.to_variant(),
                            Vector3::new(pos.x, pos.y, pos.z).to_variant(),
                            yaw.to_variant(),
                            (sequence as i64).to_variant(),
                            (driver_ack as i64).to_variant(),
                        ],
                    );
                }
                Incoming::PlayerAboard {
                    id,
                    vehicle,
                    seat,
                    deck_pos,
                    deck_yaw,
                } => {
                    self.base_mut().emit_signal(
                        "player_aboard",
                        &[
                            id.to_variant(),
                            vehicle.to_variant(),
                            (seat as i64).to_variant(),
                            Vector3::new(deck_pos.x, deck_pos.y, deck_pos.z).to_variant(),
                            deck_yaw.to_variant(),
                        ],
                    );
                }
                Incoming::PassengerPosition {
                    id,
                    vehicle,
                    deck_pos,
                    deck_yaw,
                    sequence,
                } => {
                    self.base_mut().emit_signal(
                        "passenger_position",
                        &[
                            id.to_variant(),
                            vehicle.to_variant(),
                            Vector3::new(deck_pos.x, deck_pos.y, deck_pos.z).to_variant(),
                            deck_yaw.to_variant(),
                            (sequence as i64).to_variant(),
                        ],
                    );
                }
                Incoming::SkillProgressSnapshot {
                    weapon,
                    armor,
                    casting,
                    utility,
                } => {
                    let split =
                        |entries: &[(String, u32)]| -> (PackedStringArray, PackedInt32Array) {
                            let mut keys = PackedStringArray::new();
                            let mut scores = PackedInt32Array::new();
                            keys.resize(entries.len());
                            scores.resize(entries.len());
                            for (i, (k, s)) in entries.iter().enumerate() {
                                keys[i] = GString::from(k.as_str());
                                scores[i] = *s as i32;
                            }
                            (keys, scores)
                        };
                    let (wk, ws) = split(&weapon);
                    let (ak, asc) = split(&armor);
                    let (ck, cs) = split(&casting);
                    let (uk, us) = split(&utility);
                    self.base_mut().emit_signal(
                        "skill_progress_snapshot",
                        &[
                            wk.to_variant(),
                            ws.to_variant(),
                            ak.to_variant(),
                            asc.to_variant(),
                            ck.to_variant(),
                            cs.to_variant(),
                        ],
                    );
                    self.base_mut().emit_signal(
                        "utility_skill_snapshot",
                        &[uk.to_variant(), us.to_variant()],
                    );
                }
                Incoming::ChatMessage {
                    speaker,
                    channel,
                    text,
                    lang,
                } => {
                    self.base_mut().emit_signal(
                        "chat_message",
                        &[
                            GString::from(speaker.as_str()).to_variant(),
                            channel.to_variant(),
                            GString::from(text.as_str()).to_variant(),
                            GString::from(lang.as_str()).to_variant(),
                        ],
                    );
                }
                Incoming::InspectResult {
                    target_char_id,
                    target_name,
                    slots,
                } => {
                    let mut keys = PackedInt32Array::new();
                    let mut paths = PackedStringArray::new();
                    keys.resize(slots.len());
                    paths.resize(slots.len());
                    for (i, (slot, path)) in slots.iter().enumerate() {
                        keys[i] = *slot as i32;
                        paths[i] = GString::from(path.as_str());
                    }
                    self.base_mut().emit_signal(
                        "inspect_result",
                        &[
                            target_char_id.to_variant(),
                            GString::from(target_name.as_str()).to_variant(),
                            keys.to_variant(),
                            paths.to_variant(),
                        ],
                    );
                }
                Incoming::CampUpdate {
                    remaining_secs,
                    active,
                } => {
                    self.base_mut().emit_signal(
                        "camp_update",
                        &[remaining_secs.to_variant(), active.to_variant()],
                    );
                }
                Incoming::Raw { channel, bytes } => {
                    let pba = packed_byte_array_from(&bytes);
                    self.base_mut().emit_signal(
                        "unhandled_server_message",
                        &[(channel as i64).to_variant(), pba.to_variant()],
                    );
                }
            }
        }
    }
}

fn classify(channel: u8, msg: ServerWorldMsg, raw: &[u8]) -> Incoming {
    match msg {
        ServerWorldMsg::ConnectOk {
            player_id,
            name,
            race,
            class,
            level,
            is_gm,
        } => Incoming::ConnectOk {
            player_id: player_id as i64,
            name,
            race,
            class,
            level,
            is_gm,
        },
        ServerWorldMsg::Heartbeat => Incoming::Heartbeat,
        ServerWorldMsg::Kick {
            reason,
            code,
            reconnect_after_secs,
        } => Incoming::Kick {
            reason,
            code: format!("{code:?}"),
            retry_after_secs: reconnect_after_secs.map_or(-1, i64::from),
        },
        ServerWorldMsg::Position {
            id,
            pos,
            vel,
            yaw,
            sequence,
        } => Incoming::Position {
            id: id as i64,
            pos,
            vel,
            yaw,
            sequence,
        },
        ServerWorldMsg::EntitySpawn {
            id,
            name,
            race,
            class,
            level,
            pos,
            yaw,
        } => Incoming::EntitySpawn {
            id: id as i64,
            name,
            race,
            class,
            level,
            pos,
            yaw,
        },
        ServerWorldMsg::EntityDespawn { id } => Incoming::EntityDespawn { id: id as i64 },
        ServerWorldMsg::HealthUpdate { id, hp, max_hp } => Incoming::HealthUpdate {
            id: id as i64,
            hp,
            max_hp,
        },
        ServerWorldMsg::ManaUpdate { id, mp, max_mp } => Incoming::ManaUpdate {
            id: id as i64,
            mp,
            max_mp,
        },
        ServerWorldMsg::StaminaUpdate { id, stamina, max } => Incoming::StaminaUpdate {
            id: id as i64,
            stamina,
            max,
        },
        ServerWorldMsg::CastStart {
            caster,
            spell_name,
            duration,
        } => Incoming::CastStart {
            caster: caster as i64,
            spell_name,
            duration,
        },
        ServerWorldMsg::CastComplete { caster, spell_name } => Incoming::CastComplete {
            caster: caster as i64,
            spell_name,
        },
        ServerWorldMsg::CastFail { caster, reason } => Incoming::CastFail {
            caster: caster as i64,
            reason,
        },
        ServerWorldMsg::BuffSnapshot { target, buffs } => Incoming::BuffSnapshot {
            target: target as i64,
            buffs,
        },
        ServerWorldMsg::Hit {
            attacker,
            target,
            amount,
            crit,
            dmg_type,
        } => Incoming::Hit {
            attacker: attacker as i64,
            target: target as i64,
            amount,
            crit,
            dmg_type: damage_type_to_u8(dmg_type),
        },
        ServerWorldMsg::ProcTriggered {
            attacker,
            target,
            proc_name,
            amount,
            crit,
            dmg_type,
        } => Incoming::ProcTriggered {
            attacker: attacker as i64,
            target: target as i64,
            proc_name,
            amount,
            crit,
            dmg_type: damage_type_to_u8(dmg_type),
        },
        // ── PD_W0028 — the trade window. ──
        ServerWorldMsg::TradeOpened {
            partner_id,
            partner_name,
        } => Incoming::TradeOpened {
            partner_id: partner_id as i64,
            partner_name,
        },
        ServerWorldMsg::TradeOfferUpdate { mine, slots, coins } => Incoming::TradeOfferUpdate {
            mine,
            slots,
            platinum: coins.platinum,
            gold: coins.gold,
            silver: coins.silver,
            copper: coins.copper,
        },
        ServerWorldMsg::TradeAcceptState { you, them } => Incoming::TradeAcceptState { you, them },
        ServerWorldMsg::TradeClosed { committed, reason } => {
            Incoming::TradeClosed { committed, reason }
        }
        ServerWorldMsg::Miss { attacker, target } => Incoming::Miss {
            attacker: attacker as i64,
            target: target as i64,
        },
        ServerWorldMsg::Evade { attacker, target } => Incoming::Evade {
            attacker: attacker as i64,
            target: target as i64,
        },
        ServerWorldMsg::EntityDied { id } => Incoming::EntityDied { id: id as i64 },
        ServerWorldMsg::EnemySpawn {
            id,
            mob_name,
            level,
            max_hp,
            hp,
            pos,
            yaw,
            replaces,
        } => Incoming::EnemySpawn {
            id: id as i64,
            mob_name,
            level,
            max_hp,
            hp,
            pos,
            yaw,
            replaces: replaces.map(|r| r as i64),
        },
        ServerWorldMsg::EntityTarget { id, target } => Incoming::EntityTarget {
            id: id as i64,
            target: target.map(|t| t as i64),
        },
        ServerWorldMsg::PetSpawn {
            id,
            owner,
            pet_name,
            level,
            max_hp,
            hp,
            pos,
            yaw,
            replaces,
        } => Incoming::PetSpawn {
            id: id as i64,
            owner: owner as i64,
            pet_name,
            level,
            max_hp,
            hp,
            pos,
            yaw,
            replaces: replaces.map(|r| r as i64),
        },
        ServerWorldMsg::InventorySnapshot { entries } => Incoming::InventorySnapshot { entries },
        ServerWorldMsg::InventoryDelta {
            location,
            slot,
            item_path,
            count,
        } => Incoming::InventoryDelta {
            location,
            slot,
            item_path,
            count,
        },
        ServerWorldMsg::LootBagSpawn {
            bag_id,
            pos,
            items,
            coins,
            creature_name,
        } => Incoming::LootBagSpawn {
            bag_id: bag_id as i64,
            pos,
            items,
            coin_platinum: coins.platinum,
            coin_gold: coins.gold,
            coin_silver: coins.silver,
            coin_copper: coins.copper,
            creature_name,
        },
        ServerWorldMsg::CorpseSpawn {
            corpse_id,
            owner_id,
            owner_name,
            pos,
        } => Incoming::CorpseSpawn {
            corpse_id: corpse_id as i64,
            owner_id: owner_id as i64,
            owner_name,
            pos,
        },
        ServerWorldMsg::CorpseContents {
            corpse_id,
            items,
            coins,
        } => Incoming::CorpseContents {
            corpse_id: corpse_id as i64,
            items,
            coin_platinum: coins.platinum,
            coin_gold: coins.gold,
            coin_silver: coins.silver,
            coin_copper: coins.copper,
        },
        ServerWorldMsg::ResurrectOffer {
            corpse_id,
            caster_name,
            xp_percent,
        } => Incoming::ResurrectOffer {
            corpse_id: corpse_id as i64,
            caster_name,
            xp_percent: xp_percent as i64,
        },
        ServerWorldMsg::Teleport { pos } => Incoming::Teleport { pos },
        ServerWorldMsg::TimeOfDay { hour } => Incoming::TimeOfDay { hour },
        ServerWorldMsg::HungerUpdate {
            hunger_secs,
            thirst_secs,
            cap_secs,
            drain_per_sec,
        } => Incoming::HungerUpdate {
            hunger_secs,
            thirst_secs,
            cap_secs,
            drain_per_sec,
        },
        ServerWorldMsg::PlayerJumped { id } => Incoming::PlayerJumped { id: id as i64 },
        ServerWorldMsg::SpellGems { gems, seeded } => Incoming::SpellGems { gems, seeded },
        ServerWorldMsg::SkillFail { skill_name, reason } => {
            Incoming::SkillFail { skill_name, reason }
        }
        ServerWorldMsg::FactionUpdate {
            faction_id,
            name,
            standing,
            level,
        } => Incoming::FactionUpdate {
            faction_id,
            name,
            standing,
            level,
        },
        ServerWorldMsg::AlignmentUpdate { score } => Incoming::AlignmentUpdate { score },
        ServerWorldMsg::LootGranted { item_path, count } => {
            Incoming::LootGranted { item_path, count }
        }
        ServerWorldMsg::LootRejected { reason } => Incoming::LootRejected { reason },
        ServerWorldMsg::GroupNotice { text } => Incoming::GroupNotice { text },
        ServerWorldMsg::XpGained {
            amount,
            current,
            to_next,
        } => Incoming::XpGained {
            amount,
            current,
            to_next,
        },
        ServerWorldMsg::KillCredit { mob_name } => Incoming::KillCredit { mob_name },
        ServerWorldMsg::QuestSnapshot { active, completed } => {
            Incoming::QuestSnapshot { active, completed }
        }
        ServerWorldMsg::QuestProgress {
            quest_id,
            objective_index,
            count,
        } => Incoming::QuestProgress {
            quest_id,
            objective_index,
            count,
        },
        ServerWorldMsg::QuestRejected {
            quest_id,
            reason,
            rollback,
        } => Incoming::QuestRejected {
            quest_id,
            reason,
            rollback,
        },
        ServerWorldMsg::QuestCompleted { quest_id } => Incoming::QuestCompleted { quest_id },
        ServerWorldMsg::LevelUp {
            new_level,
            xp,
            xp_to_next,
        } => Incoming::LevelUp {
            new_level,
            xp,
            xp_to_next,
        },
        ServerWorldMsg::CoinsUpdate { coins } => Incoming::CoinsUpdate {
            platinum: coins.platinum,
            gold: coins.gold,
            silver: coins.silver,
            copper: coins.copper,
        },
        ServerWorldMsg::BankSnapshot { coins } => Incoming::BankSnapshot {
            platinum: coins.platinum,
            gold: coins.gold,
            silver: coins.silver,
            copper: coins.copper,
        },
        ServerWorldMsg::BankRejected { reason } => Incoming::BankRejected { reason },
        ServerWorldMsg::BankItemSnapshot {
            shared,
            entries,
            bag_entries,
        } => Incoming::BankItemSnapshot {
            shared,
            entries,
            bag_entries,
        },
        ServerWorldMsg::GroupInvited { from_id, from_name } => Incoming::GroupInvited {
            from_id: from_id as i64,
            from_name,
        },
        ServerWorldMsg::GroupRoster {
            group_id,
            leader_id,
            members,
            loot_mode,
        } => {
            let mut member_ids = Vec::with_capacity(members.len());
            let mut member_names = Vec::with_capacity(members.len());
            let mut member_levels = Vec::with_capacity(members.len());
            let mut member_classes = Vec::with_capacity(members.len());
            for m in members {
                member_ids.push(m.id as i64);
                member_names.push(m.name);
                member_levels.push(i32::try_from(m.level).unwrap_or(i32::MAX));
                member_classes.push(m.class);
            }
            Incoming::GroupRoster {
                group_id: group_id as i64,
                leader_id: leader_id as i64,
                member_ids,
                member_names,
                member_levels,
                member_classes,
                loot_mode,
            }
        }
        ServerWorldMsg::DamageShieldTrigger {
            defender,
            attacker,
            amount,
            shield_name,
        } => Incoming::DamageShieldTrigger {
            defender: defender as i64,
            attacker: attacker as i64,
            amount,
            shield_name,
        },
        ServerWorldMsg::SkillProgressUpdate {
            kind,
            key,
            new_score,
        } => Incoming::SkillProgressUpdate {
            kind: kind as u8,
            key,
            new_score,
        },
        ServerWorldMsg::SkillProgressSnapshot {
            weapon,
            armor,
            casting,
            utility,
        } => Incoming::SkillProgressSnapshot {
            weapon,
            armor,
            casting,
            utility,
        },
        ServerWorldMsg::BreathUpdate {
            air_secs,
            full_secs,
        } => Incoming::BreathUpdate {
            air_secs,
            full_secs,
        },
        ServerWorldMsg::PlayerPose { id, pose } => Incoming::PlayerPose {
            id: id as i64,
            pose: pose.as_str(),
        },
        ServerWorldMsg::DoorState { door, open } => Incoming::DoorState {
            door: i64::from(door),
            open,
        },
        ServerWorldMsg::DoorStates { open } => Incoming::DoorStates {
            open: open.into_iter().map(i32::from).collect(),
        },
        ServerWorldMsg::VehicleSpawn {
            id,
            kind,
            owner,
            pos,
            yaw,
        } => Incoming::VehicleSpawn {
            id: id as i64,
            kind,
            owner: owner as i64,
            pos,
            yaw,
        },
        ServerWorldMsg::VehiclePosition {
            id,
            pos,
            yaw,
            sequence,
            driver_ack,
        } => Incoming::VehiclePosition {
            id: id as i64,
            pos,
            yaw,
            sequence,
            driver_ack,
        },
        // On foot again is vehicle 0: no vehicle has that id.
        ServerWorldMsg::PlayerAboard {
            id,
            vehicle,
            seat,
            deck_pos,
            deck_yaw,
        } => Incoming::PlayerAboard {
            id: id as i64,
            vehicle: vehicle.map_or(0, |v| v as i64),
            seat,
            deck_pos,
            deck_yaw,
        },
        ServerWorldMsg::PassengerPosition {
            id,
            vehicle,
            deck_pos,
            deck_yaw,
            sequence,
        } => Incoming::PassengerPosition {
            id: id as i64,
            vehicle: vehicle as i64,
            deck_pos,
            deck_yaw,
            sequence,
        },
        ServerWorldMsg::ChatMessage {
            speaker,
            channel: ch,
            text,
            lang,
        } => Incoming::ChatMessage {
            speaker,
            channel: chat_channel_to_int(ch),
            text,
            lang,
        },
        ServerWorldMsg::InspectResult {
            target_char_id,
            target_name,
            slots,
        } => Incoming::InspectResult {
            target_char_id,
            target_name,
            slots,
        },
        ServerWorldMsg::CampUpdate {
            remaining_secs,
            active,
        } => Incoming::CampUpdate {
            remaining_secs: remaining_secs as i64,
            active,
        },
        // Other variants get bubbled up raw. As their handlers land, add
        // typed `match` arms here.
        _ => Incoming::Raw {
            channel,
            bytes: raw.to_vec(),
        },
    }
}

fn chat_channel_to_int(channel: protocol::world::ChatChannel) -> i64 {
    use protocol::world::ChatChannel as C;
    match channel {
        C::Say => 0,
        C::Ooc => 1,
        C::Group => 2,
        C::Tell => 3,
        C::Guild => 4,
        C::Raid => 5,
        C::Auction => 6,
        C::System => 7,
        C::Shout => 8,
    }
}

fn int_to_chat_channel(value: i64) -> Option<protocol::world::ChatChannel> {
    use protocol::world::ChatChannel as C;
    Some(match value {
        0 => C::Say,
        1 => C::Ooc,
        2 => C::Group,
        3 => C::Tell,
        4 => C::Guild,
        5 => C::Raid,
        6 => C::Auction,
        7 => C::System,
        8 => C::Shout,
        _ => return None,
    })
}

/// DamageType u8-discriminant conversion. Kept inside this crate so the
/// wire enum can grow without touching call sites. Unknown values fall
/// back to Physical — same direction the existing GDScript mirror
/// (NetProtocol.DamageType) assumes.
fn damage_type_to_u8(t: protocol::world::DamageType) -> u8 {
    use protocol::world::DamageType as DT;
    match t {
        DT::Physical => 0,
        DT::Fire => 1,
        DT::Ice => 2,
        DT::Lightning => 3,
        DT::Arcane => 4,
        DT::Holy => 5,
        DT::Nature => 6,
        DT::Spirit => 7,
        DT::Shadow => 8,
        DT::Poison => 9,
    }
}

fn damage_type_from_u8(n: u8) -> protocol::world::DamageType {
    use protocol::world::DamageType as DT;
    match n {
        1 => DT::Fire,
        2 => DT::Ice,
        3 => DT::Lightning,
        4 => DT::Arcane,
        5 => DT::Holy,
        6 => DT::Nature,
        7 => DT::Spirit,
        8 => DT::Shadow,
        9 => DT::Poison,
        _ => DT::Physical,
    }
}

fn decode_server(bytes: &[u8]) -> Option<ServerWorldMsg> {
    bincode::serde::decode_from_slice::<ServerWorldMsg, _>(bytes, bincode_cfg())
        .ok()
        .map(|(m, _)| m)
}

fn packed_byte_array_from(bytes: &[u8]) -> PackedByteArray {
    bytes.iter().copied().collect()
}

/// Channel layout matching `crates/projectdawn-server/src/world/mod.rs`. Any
/// drift in `available_bytes_per_tick`, `max_memory_usage_bytes`, or the
/// `SendType` per channel will silently fail the renet handshake.
fn connection_config_matching_server() -> ConnectionConfig {
    let chans = vec![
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
    ];
    ConnectionConfig {
        available_bytes_per_tick: 60_000,
        server_channels_config: chans.clone(),
        client_channels_config: chans,
    }
}

#[cfg(test)]
mod kick_retry_tests {
    use super::*;
    use protocol::world::KickCode;

    // The live relogin countdown: the kick's reconnect_after_secs reaches the
    // client as retry_after_secs, and a kick with none says -1.
    #[test]
    fn a_kick_carries_its_retry_time_to_the_client() {
        let with = ServerWorldMsg::Kick {
            reason: "You already have a character in this world.".into(),
            code: KickCode::DuplicateLogin,
            reconnect_after_secs: Some(27),
        };
        match classify(CHANNEL_SYSTEM, with, &[]) {
            Incoming::Kick {
                code,
                retry_after_secs,
                ..
            } => {
                assert_eq!(code, "DuplicateLogin");
                assert_eq!(retry_after_secs, 27);
            }
            _ => panic!("a Kick classifies as Incoming::Kick"),
        }
        let without = ServerWorldMsg::Kick {
            reason: "Banned.".into(),
            code: KickCode::BannedNow,
            reconnect_after_secs: None,
        };
        match classify(CHANNEL_SYSTEM, without, &[]) {
            Incoming::Kick {
                retry_after_secs, ..
            } => assert_eq!(retry_after_secs, -1),
            _ => panic!("a Kick classifies as Incoming::Kick"),
        }
    }
}
