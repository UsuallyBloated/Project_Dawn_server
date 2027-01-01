//! Decoded application-message handlers. The tick loop ([`super::tick`])
//! dispatches incoming bytes to these; they mutate the connection state
//! and may queue replies on the renet server for the next packet flush.

use super::{
    budgets::IntentClass,
    connection::{DevCmdAuth, PerConnection, Vec3f},
    entity::Entity,
    groups::{Group, GroupId, GroupManager},
    loot::LootBag,
    tick::{goes_off_at, PVP_OFF_AFTER},
    CHANNEL_POSITION, CHANNEL_SYSTEM,
};
use bincode::config::standard as bincode_cfg;
use protocol::world::{ClientWorldMsg, Coins, GroupMember, IdKind, KickCode, ServerWorldMsg, Vec3};
use renet::{ClientId, RenetServer};
use std::collections::HashMap;
use std::time::Instant;

/// Outcome of dispatching a single decoded `ClientWorldMsg`. The tick loop
/// uses this to decide whether to keep the connection, tear it down, or
/// follow up with multi-client side effects (EntitySpawn fan-out when a
/// client enters the world, resource fan-out on ResourceUpdate, etc.).
pub enum Outcome {
    Continue,
    Disconnect,
    /// `conn.in_world` transitioned false → true this dispatch (i.e. client
    /// sent `EnterWorld` after leaving the lobby). The tick loop owes the
    /// new client EntitySpawns for every existing in_world peer, and every
    /// existing in_world peer an EntitySpawn for the new client. Peers
    /// don't see a body until the owner has left the lobby — fixes the
    /// "A sees B's static capsule while B is at Enter World" artifact.
    JustEnteredWorld,
    /// Track 4 sub-task 2 — owning client started casting. Tick loop fans
    /// out CastStart inline (cast events are infrequent enough that
    /// per-message fan-out beats coalescing).
    CastStartFanOut {
        spell_name: String,
        duration: f32,
    },
    /// Owning client completed a cast. Tick loop fans out CastComplete.
    CastCompleteFanOut {
        spell_name: String,
    },
    /// Owning client's cast was interrupted / cancelled. Tick loop fans out
    /// CastFail.
    CastFailFanOut {
        reason: String,
    },
    /// Track 4 sub-task 4 — combat outcome from the attacker's POV. Pure
    /// visual fan-out; payload travels verbatim in the matching server
    /// variant.
    HitFanOut {
        target: u64,
        amount: i32,
        crit: bool,
        dmg_type: protocol::world::DamageType,
    },
    MissFanOut {
        target: u64,
    },
    EvadeFanOut {
        target: u64,
    },
    /// Track 4 sub-task 5 — dying client signaled HP-zero. Tick loop fans
    /// out EntityDied to in_world peers.
    DeathFanOut,
    /// Track 22.H — player retargeted. Tick loop fans an `EntityTarget`
    /// (reused from the enemy-target broadcast) so peers' ToT frames
    /// can resolve what the tracked remote player is attacking.
    PlayerTargetFanOut {
        target: Option<protocol::world::EntityId>,
    },
    /// Track 6 sub-task 2 — player → server attack intent. The handler
    /// has already validated `conn.in_world` and the message decoded
    /// cleanly; the tick loop runs `combat::calc_swing` against the
    /// attacker's PerConnection + weapon path, then validates the
    /// target (alive, in range) and applies the resulting damage.
    AttackIntent {
        attacker: u64,
        target_id: protocol::world::EntityId,
        // The wire `Attack.weapon_path` is dropped at this boundary: the resolver
        // derives the weapon from the server's equipment map, never the client's
        // claim (Phase 1 exploit gate, finding 5). `is_offhand` stays — it selects
        // the equip slot (0 main / 1 off).
        is_offhand: bool,
        dmg_type: protocol::world::DamageType,
    },

    /// An active skill (client-authority audit item 6). The handler has
    /// checked the skill is known, the class has it, the user is not
    /// stunned or mesmerized, the cooldown has run and the stamina is there;
    /// the tick loop resolves the target, charges the stamina, stamps the
    /// cooldown and runs the swing or the effect.
    UseSkillIntent {
        user: u64,
        skill_name: String,
        target_id: Option<protocol::world::EntityId>,
    },

    /// Track 6 sub-task 3b — player → server spell-cast intent. The
    /// tick loop resolves the spell name in spells.toml, validates
    /// mana / target, applies the authoritative damage or heal, and
    /// fans Hit + HealthUpdate / ManaUpdate.
    ///
    /// Track 10 — `cast_name_at_dispatch` / `cast_set_at_at_dispatch`
    /// snapshot the caster's cast cache at the moment this CastSpell
    /// was decoded. The tick loop's gate uses them to verify that a
    /// matching CastStartBroadcast actually ran for long enough. We
    /// snapshot here (rather than re-reading conn at gate time)
    /// because CastComplete arrives in the same incoming batch as
    /// CastSpell and would clear the cache before the gate fires.
    CastSpellIntent {
        caster: u64,
        spell_name: String,
        target_id: Option<protocol::world::EntityId>,
        cast_name_at_dispatch: String,
        cast_set_at_at_dispatch: Option<std::time::Instant>,
        /// Track 17.2 — caster pos at CastStart time, snapshotted at
        /// dispatch for the movement-during-cast gate. Vec3f::ZERO when
        /// no cast was in flight (instant casts skip the gate anyway).
        cast_start_pos_at_dispatch: super::connection::Vec3f,
    },

    /// Track 6 sub-task 5 — player → server group intents. The tick
    /// loop's post-dispatch sweep resolves them against the
    /// groups::GroupManager singleton.
    GroupInviteIntent {
        inviter: u64,
        target_name: String,
    },
    GroupAcceptIntent {
        invitee: u64,
        from: u64,
    },
    GroupLeaveIntent {
        member: u64,
    },
    GroupKickIntent {
        leader: u64,
        target_name: String,
    },
    /// PD_W0014 — leader sets the group's loot mode. Resolved in the
    /// tick loop (validate leader, set mode, re-fan roster).
    SetGroupLootModeIntent {
        leader: u64,
        mode: u8,
    },
    /// PD_W0014 — leader hands leadership to another member. Resolved in
    /// the tick loop (validate, set leader, re-fan roster).
    PassLeadershipIntent {
        leader: u64,
        new_leader: u64,
    },
    /// PD_W0014 — a player toggled `/autosplit` to a new value. Resolved
    /// in the tick loop (look up the toggler's group + name, fan a
    /// `GroupNotice` to their group-mates). `char_id` is the toggler.
    AutosplitNoticeIntent {
        char_id: u64,
        on: bool,
    },
    /// Track 12 Piece A — player → server pet command. Tick loop
    /// resolves the owner's pet, validates the target if `command ==
    /// ATTACK`, then sets `pet.target` + `pet.command_at` (sticky
    /// override that beats `last_attacked_enemy` inheritance until
    /// it decays).
    PetCommandIntent {
        owner: u64,
        command: u8,
        target_id: Option<protocol::world::EntityId>,
    },

    /// Track 13.2 — player → server inventory move. Tick loop
    /// validates src/dst, mutates `PerConnection.inventory`, and
    /// fans `InventoryDelta` for each affected slot.
    MoveItemIntent {
        owner: u64,
        src_location: String,
        src_slot: u32,
        dst_location: String,
        dst_slot: u32,
    },

    // ── PD_W0028 — trade window intents. All validation happens in the
    //    tick apply phase, which owns the TradeManager and both parties'
    //    inventories; the handler only gates in_world (and the dead-state
    //    whitelist upstream refuses every one of these while dead). ──
    TradeRequestIntent {
        requester: u64,
        target: u64,
    },
    TradeOfferItemIntent {
        owner: u64,
        window_slot: u8,
        from_location: String,
        from_slot: u32,
    },
    TradeRetrieveItemIntent {
        owner: u64,
        window_slot: u8,
    },
    TradeOfferCoinsIntent {
        owner: u64,
        coins: protocol::world::CoinAmount,
    },
    TradeAcceptIntent {
        owner: u64,
    },
    TradeCancelIntent {
        owner: u64,
    },

    /// Track 13.2.b — split `count` items off src into dst. Both
    /// locations are 'base' for now; bag locations defer to 13.2.c.
    SplitStackIntent {
        owner: u64,
        src_location: String,
        src_slot: u32,
        dst_location: String,
        dst_slot: u32,
        count: u32,
    },

    /// Track 13.2.b — drop `count` items at the player's feet as
    /// a server-owned loot bag. `count == 0` drops the whole stack.
    DropItemIntent {
        owner: u64,
        location: String,
        slot: u32,
        count: u32,
    },

    /// Track 15.1 — destroy `count` items outright (no loot bag, no
    /// recovery). `count == 0` removes the whole stack.
    DestroyItemIntent {
        owner: u64,
        location: String,
        slot: u32,
        count: u32,
    },

    /// Track 15.2 — consume one unit of the entry at
    /// `(location, slot)`. Server validates the item is a consumable
    /// (food / drink / heal-on-use), decrements the stack, fans
    /// `InventoryDelta`, and applies the heal / food-buff / drink-buff
    /// via the existing buff + resource pipeline (fans
    /// `HealthUpdate` / `ManaUpdate` / `BuffSnapshot` as appropriate).
    UseConsumableIntent {
        owner: u64,
        location: String,
        slot: u32,
    },

    /// Track 15.2 follow-up — server-side GM `/give` so client-only
    /// items stop diverging from server inventory. Pre-parsed in the
    /// dispatch arm: the line `give <item name> [qty]` becomes
    /// `(item_name, qty)`. Apply phase looks up the item by name and
    /// calls `add_item_locating`, then fans `InventoryDelta` per
    /// touched slot. Gated on `can_use_dev_cmds` (dev server or a GM
    /// account), same as the other dev commands.
    GmGiveIntent {
        owner: u64,
        item_name: String,
        qty: u32,
    },

    /// Track 13.3 — equip item from a base slot into a paperdoll
    /// slot (potentially swapping with the previously equipped
    /// item).
    EquipItemIntent {
        owner: u64,
        src_location: String,
        src_slot: u32,
        equip_slot: u8,
    },

    /// Track 13.3 — unequip item from a paperdoll slot into a base
    /// slot (potentially swapping with the previously held item).
    UnequipItemIntent {
        owner: u64,
        equip_slot: u8,
        dst_location: String,
        dst_slot: u32,
    },

    /// Track 14 follow-up — buy `qty` of `item_name` from the
    /// vendor identified by `vendor_id`. Server validates the item
    /// exists in the registry, charges `vendor_price * qty` from
    /// the player's coins, and grants the stack via
    /// `add_item_locating`. The vendor_id is currently informational
    /// (server doesn't yet have NPCs so stock-by-vendor validation
    /// is deferred); registry price + coin balance + inventory cap
    /// are all enforced.
    BuyItemIntent {
        owner: u64,
        vendor_id: protocol::world::EntityId,
        item_name: String,
        qty: u32,
    },

    /// Track 14 follow-up — sell `qty` items from the player's
    /// `slot` (base or bag). Server looks up the item, computes
    /// `vendor_price / 2 * qty`, credits coins, removes from
    /// inventory. Equip-slot sells are rejected (sell from your
    /// paperdoll isn't a thing — unequip first).
    SellItemIntent {
        owner: u64,
        slot: protocol::world::SlotRef,
        qty: u32,
    },

    /// PD_W0015 — Banker, slice 1. Move `coins` from the player's carried
    /// wallet into their bank (validated + applied in the tick loop).
    BankDepositIntent {
        owner: u64,
        coins: protocol::world::CoinAmount,
    },
    /// PD_W0015 — Banker, slice 1. Move `coins` from the bank to the wallet.
    BankWithdrawIntent {
        owner: u64,
        coins: protocol::world::CoinAmount,
    },
    /// PD_W0015 — Banker, slice 1. Convert `qty` coins of `from_tier` into
    /// `to_tier` on the carried wallet (tiers 0 = copper … 3 = platinum).
    BankExchangeIntent {
        owner: u64,
        from_tier: u8,
        to_tier: u8,
        qty: u32,
    },

    /// PD_W0016 — Banker, slice 2. Quick-transfer the whole stack at
    /// `(src_location, src_slot)` into a bank item vault (`shared` selects
    /// per-character vs account-shared).
    BankStoreItemIntent {
        owner: u64,
        src_location: String,
        src_slot: u32,
        shared: bool,
    },
    /// PD_W0016 — Banker, slice 2. Quick-transfer the whole stack at
    /// `vault_slot` back into inventory (`shared` selects the vault); with
    /// `inner_slot`, the stack in that inner slot of the bag banked there.
    BankWithdrawItemIntent {
        owner: u64,
        shared: bool,
        vault_slot: u32,
        inner_slot: Option<u32>,
    },
    /// PD_W0032 — one click on a vault cell in the cursor grammar: lift the
    /// cell into the hand (`to_cursor`) or place the hand into it.
    BankMoveItemIntent {
        owner: u64,
        shared: bool,
        vault_slot: u32,
        inner_slot: Option<u32>,
        to_cursor: bool,
    },

    /// PD_W0035 — a player works a door (world/doors.rs). The tick's door step
    /// has the ground, the doors and everyone's place, and decides.
    UseDoorIntent {
        user: ClientId,
        door: u16,
        open: bool,
    },

    /// Track 5 sub-task 4 — player → server pickup intent for one slot
    /// of a loot bag. The tick loop validates bag existence + slot
    /// index + pickup range, removes the stack, sends `LootGranted`
    /// privately, and either re-broadcasts the bag (still has items)
    /// or EntityDespawns it (empty now).
    LootItemIntent {
        looter: u64,
        bag_id: protocol::world::EntityId,
        slot: u32,
    },
    /// Player → server "take everything in the bag" intent. Behaves
    /// like a LootItemIntent for every remaining slot, ordered by the
    /// bag's current item list.
    LootAllIntent {
        looter: u64,
        bag_id: protocol::world::EntityId,
    },
    /// PD_W0027 — ground pickup to the cursor slot. Resolved with the
    /// full loot-window gate set plus the cursor rules (single stack,
    /// zero coin, empty hand).
    LootToCursorIntent {
        looter: u64,
        bag_id: protocol::world::EntityId,
    },
    /// PD_W0022 — corpse / resurrection Slice 3. The dead player accepted (or
    /// declined) a resurrection offer on their corpse. The tick loop reads the
    /// owner's recorded pending offer, and on accept summons the player to the
    /// corpse + refunds a % of that death's lost xp + marks the corpse rezzed.
    /// A respawn moved the player to their bind point. The tick loop fans the
    /// `Teleport` so the client snaps there instead of being dragged back to the
    /// death site by the next authoritative Position.
    RespawnTeleport {
        pos: super::connection::Vec3f,
    },
    /// The player bound their soul at their current location (Soul Binder NPC).
    /// `conn.bind` is already updated synchronously; this carries the write to
    /// the tick loop, which owns the DB pool.
    BindIntent {
        char_id: i64,
        zone: Option<String>,
        pos: (f32, f32, f32),
    },
    ResurrectAcceptIntent {
        responder: u64,
        corpse_id: protocol::world::EntityId,
        accept: bool,
    },
    /// PD_W0023 — dev-gated world-mob spawn (Test Panel in launcher mode). The
    /// handler validates the dev gate + builds the template; the tick loop owns
    /// the enemies map / AOI grid, so it does the actual insert + EnemySpawn fan.
    DevSpawnMobIntent {
        pos: super::connection::Vec3f,
        mob: super::zones::MobTemplate,
    },
    /// Dev-gated "Despawn All Enemies" (Test Panel). The handler checks the
    /// gate and queues the audit row; the tick loop removes every unowned
    /// enemy visible from `pos`, since it owns the enemies map and the AOI,
    /// and tells `requester` how many went.
    DevDespawnEnemiesIntent {
        requester: ClientId,
        pos: super::connection::Vec3f,
    },
    /// Dev-gated fling (Test Panel): the tick loop lifts `requester` by
    /// `height` and sets it falling, since it holds the fan.
    DevFlingIntent {
        requester: ClientId,
        height: f32,
    },
    /// Vehicles: go aboard `vehicle` (`seat` may be `ANY_SEAT`), or to another
    /// seat, or the deck (`ON_DECK`), of the one already boarded.
    /// `tick/vehicles.rs` decides, where the vehicles and the enemies are.
    BoardIntent {
        requester: ClientId,
        vehicle: protocol::world::EntityId,
        seat: u8,
    },
    /// Vehicles: leave the vehicle the requester is aboard.
    DisembarkIntent {
        requester: ClientId,
    },
    /// GM flight (`GmCommand` `fly <m/s>` / `fly off`), dev-gated and audited
    /// in the handler: `Some(speed)` takes to the air or changes speed,
    /// `None` lets go. The tick loop applies it, since the takeoff wipes the
    /// flier from every mob's hate (docs/design/handoff_gm_flight.md).
    FlyIntent {
        requester: ClientId,
        speed: Option<f32>,
    },
    /// A `Consider` of a mob (factions, 2026-10-23): answered in the tick
    /// loop, which holds the enemies map.
    ConsiderIntent {
        requester: ClientId,
        target_id: protocol::world::EntityId,
    },
    /// The spell bar changed (a memorize, a forget or the one-time seed): the
    /// tick loop writes it to `character_spell_gems`, where the pool is.
    SpellGemsChanged {
        char_id: i64,
        gems: Vec<(i32, String)>,
        seeded: bool,
    },
    /// PD_W0023 — server-authoritative quest turn-in. The tick loop validates
    /// against the server quest table + the character's completed set +
    /// (PD_W0024) full objective progress, persists the completion FIRST,
    /// then awards the server-computed XP.
    CompleteQuestIntent {
        responder: u64,
        quest_id: String,
    },
    /// PD_W0024 — accept a quest so the server starts counting its objectives.
    /// The tick loop validates (known id, level_req, not active, not
    /// completed, active cap), seeds zeroed progress, and persists; failures
    /// answer with a private `QuestRejected`.
    AcceptQuestIntent {
        responder: u64,
        quest_id: String,
    },
    /// PD_W0024 — drop an active quest: the tick loop forgets the quest and
    /// deletes its progress row (re-accepting starts from zero; the completed
    /// record is untouched, so no repeat payout opens up).
    AbandonQuestIntent {
        responder: u64,
        quest_id: String,
    },
    /// Player → server chat. Handler returns this; the tick loop fans
    /// `ChatMessage` to recipients based on `channel`:
    /// - Say  → in-world peers within `SAY_RANGE` (sender excluded)
    /// - Shout / Ooc → every in-world peer (sender excluded)
    /// - Group → the sender's group (sender excluded), who are named to the
    ///   sender where they had no room for it
    /// - Tell → the one connection whose `name` matches `target_name`
    ///   (case-insensitive). On no-match the tick loop sends a system
    ///   `ChatMessage` back to the sender.
    /// - The others (Guild, Raid, Auction, System) are ignored: nobody may
    ///   speak on them yet.
    ChatFanOut {
        channel: protocol::world::ChatChannel,
        text: String,
        speaker: String,
        target_name: Option<String>,
    },
    /// Player → server inspect request. Tick loop looks up the target's
    /// connection by char_id, reads `inventory.equipment`, and sends
    /// `InspectResult` back to the inspector only (using the dispatch
    /// `client_id` directly, so this variant carries only the target).
    InspectIntent {
        target_char_id: i64,
    },
}

/// Real quest ids are snake_case; rejecting anything else at the door keeps
/// attacker-controlled strings (newlines, control chars) out of the logs and
/// the tick loop entirely. Shared by the Accept / Abandon / CompleteQuest arms.
fn quest_id_well_formed(quest_id: &str) -> bool {
    !quest_id.is_empty()
        && quest_id.len() <= 64
        && quest_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The most characters one chat line carries (EQ II's chat box took about 250;
/// user, 2026-10-26). The client's chat line refuses typing past it, so the
/// line every player sees is the line its sender sent; this cut only bites on a
/// forged client. Kept in lockstep with `ChatChannel.MAX_CHARS` (counted the
/// same way: Unicode scalar values, which is what a Godot String's length is).
pub const MAX_CHAT_CHARS: usize = 250;

/// What a client-cancelled cast is relayed to peers as. The client's own
/// `CastFailBroadcast` reason is never shown anywhere (a peer only ends the
/// bar it drew), so the relay carries this one word rather than whatever a
/// client wrote.
pub const CAST_CANCELLED_RELAY: &str = "cancelled";

/// The highest a GM may fling themselves (`DevFling`): high enough that the
/// landing kills most characters (1,441 points), so a deadly fall can be
/// tested, and bounded, so no height a client sends puts a body wherever it
/// likes.
pub const MAX_FLING_HEIGHT: f32 = 100.0;

/// The refusal a GM in flight gets for a cast or a skill: a flier does not
/// fight (docs/design/handoff_gm_flight.md, the user's call 5). The client
/// refuses first with the same words, so only a modified client meets this.
pub const FLYING_REFUSAL: &str = "You cannot do that while flying.";

/// The refusal anyone aboard a vehicle gets for a swing, a cast, a skill, a
/// `/pet attack`, a drop, a loot or a bind, and anyone in a seat for a `Sit`:
/// nobody fights from a vehicle or leaves anything from one (the client
/// repo's docs/design/vehicles.md, sections 3.7 and 3.8). The client refuses
/// first with the same words.
pub const ABOARD_REFUSAL: &str = "You cannot do that while aboard.";

/// The line a body that can touch nothing is refused with (`untouchable`: a
/// GM in flight, anyone aboard a vehicle), `None` for a body that may act.
/// Asked here when a message arrives, and again by every tick step that acts
/// on a queued message after the step that takes people aboard
/// (`vehicles::apply_requests`): a `Board` and a `LootAll` or a `UseDoor`
/// drained in one tick were both let through here, with the body still on
/// foot, and the second was then carried out from the seat the first had
/// given it, measured from where the vehicle had put the body (the review of
/// 2026-12-24).
pub fn untouchable_refusal(conn: &PerConnection) -> Option<&'static str> {
    if conn.aboard.is_some() {
        Some(ABOARD_REFUSAL)
    } else if conn.flight.is_some() {
        Some(FLYING_REFUSAL)
    } else {
        None
    }
}

/// The speed a `GmCommand` `fly` argument asks for: `Some(None)` to land,
/// `Some(Some(speed))` to fly, `None` for anything else (a speed that is not
/// a finite number inside [`MIN_FLY_SPEED`, `MAX_FLY_SPEED`], rule A3). An
/// empty argument is the default speed.
fn parse_fly_arg(arg: &str) -> Option<Option<f32>> {
    if arg.eq_ignore_ascii_case("off") {
        return Some(None);
    }
    if arg.is_empty() {
        return Some(Some(super::DEFAULT_FLY_SPEED));
    }
    let speed: f32 = arg.parse().ok()?;
    let in_range =
        speed.is_finite() && (super::MIN_FLY_SPEED..=super::MAX_FLY_SPEED).contains(&speed);
    in_range.then_some(Some(speed))
}

/// Cut `text` to at most `max_chars` characters. Counting characters, never
/// slicing by byte: `&text[..n]` panics when `n` falls inside a multibyte
/// character, and a panic in the tick task takes the whole server down, so
/// every cut of client text goes through here.
fn truncate_to_chars(mut text: String, max_chars: usize) -> String {
    if let Some((cut, _)) = text.char_indices().nth(max_chars) {
        text.truncate(cut);
    }
    text
}

/// The gate every dev/GM command goes through: authorize it, charge its
/// budget and queue its audit row in one step (`authorize_dev_cmd`). True
/// only when the command should run. An unauthorized client gets silence (a
/// reply would be an oracle for whether dev commands are on); an authorized
/// one over its budget is told, at most once a second.
///
/// Call it at the point the command is about to take effect, after every
/// other precondition, so a row is only written for a command that runs. A
/// new dev command that gates on this cannot forget its audit row.
fn dev_cmd_allowed(
    server: &mut RenetServer,
    conn: &mut PerConnection,
    client_id: ClientId,
    now: Instant,
    command: &'static str,
    args: String,
) -> bool {
    match conn.authorize_dev_cmd(now, command, args) {
        DevCmdAuth::Allowed => true,
        DevCmdAuth::Denied => false,
        DevCmdAuth::RateLimited { notify } => {
            if notify {
                send_refusal(
                    server,
                    client_id,
                    "Dev commands are rate limited; that one was not run.",
                );
            }
            false
        }
    }
}

/// Which budget an intent draws on (`budgets.rs`), or none of its own. The
/// match is exhaustive on purpose: a new intent does not compile until it is
/// placed, so none can slip past the budgets by being forgotten.
pub fn intent_class(msg: &ClientWorldMsg) -> Option<IntentClass> {
    use ClientWorldMsg as M;
    match msg {
        // Things moved about in one's own bags and in the trade window, and
        // the beginning of a memorize (each answers with the slots it touched,
        // or with the whole bar).
        M::MoveItem { .. }
        | M::SplitStack { .. }
        | M::EquipItem { .. }
        | M::UnequipItem { .. }
        | M::TradeOfferItem { .. }
        | M::TradeRetrieveItem { .. }
        | M::MemorizeStart { .. } => Some(IntentClass::Inventory),
        // Written down each time. A save in the tick that carries it out:
        // what is dropped or looted, a quest taken or given up, a spell bar
        // changed, a bind, a trade closed, a resurrection taken. Or a row in
        // the books of items and coin, which the next save writes one by one:
        // the bank, the merchants, whatever is eaten or destroyed.
        M::DropItem { .. }
        | M::LootItem { .. }
        | M::LootAll { .. }
        | M::LootToCursor { .. }
        | M::AcceptQuest { .. }
        | M::AbandonQuest { .. }
        | M::CompleteQuest { .. }
        | M::MemorizeFinish
        | M::ForgetSpell { .. }
        | M::SeedSpellGems { .. }
        | M::BindAtCurrentLocation
        | M::TradeAccept
        | M::ResurrectAccept { .. }
        | M::BankDepositCoins { .. }
        | M::BankWithdrawCoins { .. }
        | M::BankExchange { .. }
        | M::BankStoreItem { .. }
        | M::BankWithdrawItem { .. }
        | M::BankMoveItem { .. }
        | M::BuyItem { .. }
        | M::SellItem { .. }
        | M::DestroyItem { .. }
        | M::UseConsumable { .. } => Some(IntentClass::Books),
        // Said to somebody who has not asked: chat, an invitation, an offer
        // to trade, the word to a group that somebody's coin is shared.
        M::Chat { .. }
        | M::GroupInvite { .. }
        | M::TradeRequest { .. }
        | M::SetAutosplit { .. } => Some(IntentClass::Speech),
        // Fan-outs to peers, and handlers that answer or write a log line per
        // message: the cosmetic broadcasts, the group, pet commands, skills
        // (each use answers, a refusal with a SkillFail), songs, consider,
        // inspect, the sit and stand, the camp, a door worked (its change goes
        // to everyone in the world), and a vehicle boarded or left.
        M::CastStartBroadcast { .. }
        | M::CastCompleteBroadcast { .. }
        | M::CastFailBroadcast { .. }
        | M::BuffSnapshotBroadcast { .. }
        | M::HitBroadcast { .. }
        | M::MissBroadcast { .. }
        | M::EvadeBroadcast { .. }
        | M::DeathBroadcast
        | M::EquipUpdate { .. }
        | M::InspectPlayer { .. }
        | M::SetTarget { .. }
        | M::Sit
        | M::Stand
        | M::GroupAcceptInvite { .. }
        | M::GroupLeave
        | M::GroupKick { .. }
        | M::SetGroupLootMode { .. }
        | M::PassLeadership { .. }
        | M::PetCommand { .. }
        | M::PvpToggle { .. }
        | M::Camp
        | M::CancelCamp
        | M::UseSkill { .. }
        | M::StopSong
        | M::Consider { .. }
        | M::UseDoor { .. }
        | M::Board { .. }
        | M::Disembark => Some(IntentClass::Cosmetic),
        // Never dropped, since the last of them is the one that counts and the
        // game does not say it again: how much coin is offered (a field dragged
        // up and down), and that a trade is off (dropped, the trade stood open
        // behind a closed window, with what was offered locked). They cost
        // nobody more than the one picture of the trade a tick.
        M::TradeOfferCoins { .. } | M::TradeCancel => None,
        // Gates of their own, behind the limit on messages of every kind: the
        // lifecycle (one each per session), movement (the last few Moves are
        // read, and the newest is the one that counts), the swing-rate limit,
        // one cast per caster per tick, the dead-state gate on Respawn, and
        // every dev command (the GM command bucket, `authorize_dev_cmd`, which
        // refuses a plain account before anything runs or is written).
        M::Connect { .. }
        | M::Disconnect
        | M::Heartbeat
        | M::EnterWorld
        | M::Move { .. }
        | M::Attack { .. }
        | M::CastSpell { .. }
        | M::Respawn
        | M::GmCommand { .. }
        | M::DamageSelf { .. }
        | M::HealSelf { .. }
        | M::GiveCoins { .. }
        | M::GrantQuestXp { .. }
        | M::DevSpawnMob { .. }
        | M::DevDespawnEnemies
        | M::DevSetFaction { .. }
        | M::DevFling { .. } => None,
        // No handler: these hit the dispatcher's fall-through and cost nothing.
        M::Interact { .. }
        | M::DialogueResponse { .. }
        | M::StartCombine { .. }
        | M::StartMining { .. }
        | M::StartSkinning { .. } => None,
    }
}

/// A coin amount from a client message, refused here if any tier is negative.
/// Only a modified client sends one, so the refusal is silent (an answer would
/// only help it probe); the log line names the character.
fn client_coin_amount(
    conn: &PerConnection,
    coins: Coins,
    message: &str,
) -> Option<protocol::world::CoinAmount> {
    match protocol::world::CoinAmount::try_from(coins) {
        Ok(amount) => Some(amount),
        Err(_) => {
            tracing::info!(
                char_id = conn.char_id,
                message,
                ?coins,
                "refused a negative coin amount (a forged client)"
            );
            None
        }
    }
}

/// A client message's variant name ("UseSkill", "Sit") for logs, without its
/// fields (a chat line or a trade offer stays out of the journal).
fn message_name(msg: &ClientWorldMsg) -> String {
    let debug = format!("{msg:?}");
    debug
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or_default()
        .to_string()
}

pub fn handle_message(
    server: &mut RenetServer,
    conn: &mut PerConnection,
    client_id: ClientId,
    msg: ClientWorldMsg,
    now: Instant,
) -> Outcome {
    // A kicked connection gets no further say. The ban sweep leaves the
    // transport up for KICK_FLUSH_GRACE so the Kick can arrive, and the Kick
    // itself tells a modified client that its last second has begun; without
    // this it could spend that second dropping its valuables for an
    // accomplice or reshuffling its group.
    if conn.kicked_at.is_some() {
        return Outcome::Continue;
    }
    // The budgets (budgets.rs). Past one an intent is dropped, and no answer
    // goes out per message, which would be a flood of its own: the player is
    // told once a second, and the journal how many there were.
    if let Some(class) = intent_class(&msg) {
        if !conn.allowance.take(class, now) {
            if let Some(dropped) = conn.allowance.drop_report(class, now) {
                tracing::info!(
                    char_id = conn.char_id,
                    ?class,
                    dropped,
                    "intents dropped: over this client's budget"
                );
                if let Some(line) = class.over_budget_line() {
                    send_refusal(server, client_id, line);
                }
            }
            return Outcome::Continue;
        }
    }
    conn.touch(now);
    // ── The door ─────────────────────────────────────────────────────────
    // A client that has connected and not yet sent EnterWorld is in nobody's
    // sight: no mob can find it, no player is told of it, it does not
    // breathe. All it may do is come in, or go. Until 2026-12-23 each arm
    // below asked that for itself, and some did not: a modified client that
    // held its EnterWorld back walked the whole zone unseen and unhurt (past
    // every camp, to a corpse, to a named mob's door), was told who and what
    // was in each place it crossed, and entered, or quit and was saved, where
    // it liked; and it sat, rested and learned to meditate out of everyone's
    // reach, and came in with a cast bar already full. An honest client sends
    // nothing else from its lobby, so nobody is told.
    if !conn.in_world
        && !matches!(
            msg,
            ClientWorldMsg::Connect { .. }
                | ClientWorldMsg::EnterWorld
                | ClientWorldMsg::Heartbeat
                | ClientWorldMsg::Disconnect
        )
    {
        tracing::debug!(
            char_id = conn.char_id,
            refused = message_name(&msg),
            "refused before entering the world"
        );
        return Outcome::Continue;
    }
    // ── The dead-state gate (playtest 2026-09-23) ────────────────────────
    // A dead player looted their own corpse before respawning and kept all
    // the gear, voiding the corpse run. The death lock only covered Move,
    // bind, and the respawn handshake; everything else — loot, inventory,
    // vendor, bank, quests, combat — was open to a dead player. Whitelist
    // what the dead may do (talk, respawn, accept a res, manage the group,
    // leave; plus lifecycle traffic and the dev tools that un-stick test
    // sessions) and refuse the rest with one honest line. Move stays
    // whitelisted because its own silent gate already drops it — it arrives
    // at 20 Hz, and a chat refusal per packet would flood an old client.
    // SetTarget is allowed (2026-10-26): clicking things while dead is natural
    // and a target only matters to attacks and casts, which stay refused. The
    // line is said once per death (a client sends several messages while dead,
    // and each used to add a line); every refusal is logged by its message
    // name, the first at info and the rest at debug.
    if conn.death_processed {
        let allowed_while_dead = matches!(
            msg,
            ClientWorldMsg::Connect { .. }
                | ClientWorldMsg::EnterWorld
                | ClientWorldMsg::Disconnect
                | ClientWorldMsg::Heartbeat
                | ClientWorldMsg::Move { .. }
                | ClientWorldMsg::Respawn
                | ClientWorldMsg::DeathBroadcast
                | ClientWorldMsg::ResurrectAccept { .. }
                | ClientWorldMsg::Chat { .. }
                | ClientWorldMsg::BuffSnapshotBroadcast { .. }
                | ClientWorldMsg::GmCommand { .. }
                | ClientWorldMsg::HealSelf { .. }
                | ClientWorldMsg::GroupInvite { .. }
                | ClientWorldMsg::GroupAcceptInvite { .. }
                | ClientWorldMsg::GroupLeave
                | ClientWorldMsg::GroupKick { .. }
                | ClientWorldMsg::SetGroupLootMode { .. }
                | ClientWorldMsg::PassLeadership { .. }
                | ClientWorldMsg::SetTarget { .. }
        );
        if !allowed_while_dead {
            let refused = message_name(&msg);
            if conn.dead_refusal_told {
                tracing::debug!(char_id = conn.char_id, refused, "refused while dead");
            } else {
                tracing::info!(char_id = conn.char_id, refused, "refused while dead");
                send_refusal(server, client_id, "You cannot do that while dead.");
                conn.dead_refusal_told = true;
            }
            return Outcome::Continue;
        }
    }
    // ── The untouchable gate (GM flight, docs/design/handoff_gm_flight.md;
    // vehicles, the client repo's docs/design/vehicles.md section 3.8) ─────
    // A GM in flight and anyone aboard a vehicle do not fight: no mob can
    // reach them, so nothing they deal could be answered, and kill credit,
    // loot and XP would be had from where nothing can answer. A cast or a
    // skill is told privately (the client drops what it began); a swing is
    // dropped silently, as under a mez or a stun, since it arrives at the
    // swing rate. The honest client refuses all three first.
    if let Some(refusal) = untouchable_refusal(conn) {
        let caster = conn.char_id as u64;
        match &msg {
            ClientWorldMsg::Attack { .. } => return Outcome::Continue,
            ClientWorldMsg::CastStartBroadcast { .. } | ClientWorldMsg::CastSpell { .. } => {
                fan_out_cast_fail(server, &[client_id], caster, refusal.to_string());
                fan_out_mana_update(server, &[client_id], caster, conn.mp, conn.max_mp);
                return Outcome::Continue;
            }
            ClientWorldMsg::UseSkill { skill_name, .. } => {
                send_skill_fail(server, client_id, skill_name, refusal);
                return Outcome::Continue;
            }
            // Nor through a pet: a `/pet attack` from the air or a seat is
            // refused (the other pet commands stand; the takeoff already
            // stood the pet down). Review finding, 2026-11-15.
            ClientWorldMsg::PetCommand { command, .. }
                if *command == protocol::world::pet_command::ATTACK =>
            {
                send_refusal(server, client_id, refusal);
                return Outcome::Continue;
            }
            // Nor a door: a flier passes through walls and is in no
            // doorway, and nobody works the world from a seat or a deck.
            ClientWorldMsg::UseDoor { .. } => {
                send_refusal(server, client_id, refusal);
                return Outcome::Continue;
            }
            _ => {}
        }
    }
    // ── The aboard gate (vehicles, the design's section 3.7) ─────────────
    // What would leave something behind from aboard, or take something from
    // there: a dropped bag lands under the dropper (from an airship, on a
    // perch or the mountains), a bind would be a position in the air, and
    // loot would be had from where nothing can answer. A seat is a seat
    // already; on a deck a body sits down as it does on the ground. The GM's
    // fling and `fly` are refused in their own arms.
    if let Some(aboard) = &conn.aboard {
        let refused = match msg {
            ClientWorldMsg::DropItem { .. }
            | ClientWorldMsg::LootItem { .. }
            | ClientWorldMsg::LootAll { .. }
            | ClientWorldMsg::LootToCursor { .. }
            | ClientWorldMsg::BindAtCurrentLocation => true,
            ClientWorldMsg::Sit => aboard.seat().is_some(),
            _ => false,
        };
        if refused {
            send_refusal(server, client_id, ABOARD_REFUSAL);
            return Outcome::Continue;
        }
    }
    match msg {
        ClientWorldMsg::Connect {
            session_token: _,
            char_id,
            client_version: _,
        } => {
            // The renet ConnectToken's `client_id` already proved this
            // connection owns `char_id` (auth signed it). Defense-in-depth:
            // if the app-layer message disagrees, hang up.
            if char_id != conn.char_id as u64 {
                tracing::warn!(
                    char_id = conn.char_id,
                    got = char_id,
                    "Connect char_id mismatch — kicking"
                );
                send_kick(server, client_id, KickCode::Unknown, "char_id mismatch");
                return Outcome::Disconnect;
            }
            if conn.ready {
                // Duplicate Connect — ignore, don't tear down.
                return Outcome::Continue;
            }
            conn.ready = true;
            send_connect_ok(server, client_id, conn);
            // Initial position so the client has something to render against
            // before the first broadcast tick.
            send_position(server, client_id, conn);
            // Fan-out is deferred until the client signals it has left the
            // lobby (ClientWorldMsg::EnterWorld). Until then peers don't
            // know about this client.
            Outcome::Continue
        }

        ClientWorldMsg::EnterWorld => {
            if !conn.ready {
                // Out of order — EnterWorld without a completed Connect.
                // Drop silently; a misbehaving client doesn't deserve a
                // kick for this, and a correct client never sends it.
                return Outcome::Continue;
            }
            if conn.in_world {
                // Duplicate (player went to lobby and back? not supported
                // yet, but defensive). Ignore.
                return Outcome::Continue;
            }
            conn.in_world = true;
            Outcome::JustEnteredWorld
        }

        ClientWorldMsg::Disconnect => {
            tracing::info!(char_id = conn.char_id, "client requested disconnect");
            // Mark this leave as CLEAN so the tick loop reaps the body at once
            // instead of letting it linger as linkdead. Quit Game and a
            // completed `/camp` both route through here. Whether the body is
            // in mid-air is judged where the transport drops, not here: the
            // movement step runs after this handler and could still carry it
            // over an edge this tick (`session::handle_transport_events`).
            conn.clean_disconnect = true;
            Outcome::Disconnect
        }

        ClientWorldMsg::Heartbeat => Outcome::Continue,

        ClientWorldMsg::Move {
            sequence,
            direction,
            jumping,
            yaw,
            crouching,
            frame,
        } => {
            // Death lock: a dead player stays put. Without this you could walk
            // your corpse around during the respawn countdown, and worse, keep
            // drifting after the death sweep — which made "am I dead?" ambiguous
            // and let a player wander into more mobs while awaiting respawn.
            // Cleared by Respawn, which resets `death_processed`.
            if conn.death_processed {
                return Outcome::Continue;
            }
            // A forged non-finite direction (NaN/Inf) would slip through
            // clamp_length below (`len > max` is false for NaN) and poison
            // conn.pos — after which every `dist > RANGE` gate passes, since
            // comparisons against NaN are false: corpse loot, loot bags, res,
            // attack and spell range would all accept from anywhere. An honest
            // client can never send one, so drop it before it touches any
            // state (same shape as DevSpawnMob's payload guard). Deliberately
            // silent: only a forged client can reach this arm.
            if !direction.x.is_finite()
                || !direction.y.is_finite()
                || !direction.z.is_finite()
                || !yaw.is_finite()
            {
                return Outcome::Continue;
            }
            // Drop out-of-order Move packets (unreliable channel can reorder).
            // Also handles wraparound: u32 holds ~2.4 years at 20 Hz.
            if sequence <= conn.last_move_seq && conn.last_move_seq != 0 {
                return Outcome::Continue;
            }
            conn.last_move_seq = sequence;

            // A Move made for a place the body has left or has not reached
            // (PD_W0036): the client learns of a seat taken or a deck left
            // half a round trip after it happened, and its Moves of that
            // long were made for where it was. Read here, a run along a quay
            // would be a pull on a boat's helm, and a facing in the world a
            // facing on a deck. The Move is heard (its sequence is
            // acknowledged, the body's link is alive) and asks for nothing.
            if frame != conn.move_frame() {
                conn.latest_direction = Vec3f::ZERO;
                conn.last_move_received = Some(now);
                return Outcome::Continue;
            }

            // Track 6 sub-task 4d — CC gating. Rooted or mezzed players
            // can't move; store a zero direction so the tick loop holds
            // their position. The sequence number still increments so
            // out-of-order detection stays correct.
            let dir_v = if super::buffs::is_mezzed(&conn.active_buffs)
                || super::buffs::is_rooted(&conn.active_buffs)
                || super::buffs::is_stunned(&conn.active_buffs)
            {
                Vec3f::ZERO
            } else if let Some(aboard) = &conn.aboard {
                match aboard.place {
                    // The helm steers (the vertical too, for an air vehicle),
                    // a direction at most one long, since a vehicle flies at
                    // its kind's speed with no boost. The vehicle step
                    // decides where the vehicle goes.
                    super::connection::Place::Seat(super::vehicles::HELM) => Vec3f {
                        x: direction.x,
                        y: direction.y,
                        z: direction.z,
                    }
                    .clamp_length(1.0),
                    // Any other seat goes nowhere.
                    super::connection::Place::Seat(_) => Vec3f::ZERO,
                    // On a deck, as on the ground: across it and no more, in
                    // the deck's own frame. The walk on the deck
                    // (`world/decks.rs`) decides where that leads.
                    super::connection::Place::Deck(_) => Vec3f {
                        x: direction.x,
                        y: 0.0,
                        z: direction.z,
                    }
                    .clamp_length(1.0),
                }
            } else if conn.is_flying() {
                // GM flight: the vertical is the flier's too (climb and
                // descend), and the boost is a direction up to FLY_BOOST long.
                // The movement step clamps where it goes.
                Vec3f {
                    x: direction.x,
                    y: direction.y,
                    z: direction.z,
                }
                .clamp_length(super::FLY_BOOST)
            } else if conn.swimming {
                // A swimmer dives and rises (world/water.rs): the vertical is
                // its own while the movement step has it in swimming-depth
                // water, the whole direction clamped to one length so a
                // diagonal is no faster. The step clamps where it goes: never
                // above the floating height, never under the bed.
                Vec3f {
                    x: direction.x,
                    y: direction.y,
                    z: direction.z,
                }
                .clamp_length(1.0)
            } else {
                // Only the XZ direction is the client's. Nothing vertical is ever
                // read from it: the ground decides height (the height model,
                // `terrain::player_step` pins every player each tick), and there
                // is no gravity or jumping to simulate. (A GM in flight and a
                // swimmer are the two exceptions, above.)
                let v = Vec3f {
                    x: direction.x,
                    y: 0.0,
                    z: direction.z,
                };
                v.clamp_length(1.0)
            };
            // Store the latest intent for the tick loop to integrate exactly
            // once per tick. Integrating here would advance pos N times when
            // N Moves arrive between ticks — at typical client send rates
            // that's a ~3× speedup. The direction's length is clamped to 1
            // (a full run; a crouch sends half); the tick loop decides the
            // speed itself (RUN_SPEED's note) and multiplies by TICK_DT.
            conn.latest_direction = dir_v;
            conn.last_move_received = Some(now);
            // The facing (PD_W0029): the client's own body yaw, carried by the
            // Position fan so peers see each other turn (before it, everyone
            // faced their login yaw forever). Cosmetic: nothing reads it into
            // movement or combat, and a rooted player may still turn. Wrapped
            // into [-PI, PI) (an exact PI reads as -PI, the same facing), so a
            // forged huge value stays a facing and not a 1e30 in the database.
            // On a deck it is the facing on the deck; the vehicle step works
            // out the one in the world from it.
            let facing = super::vehicles::wrap_angle(yaw);
            match conn.aboard.as_mut().map(|a| &mut a.place) {
                Some(super::connection::Place::Deck(body)) => body.yaw = facing,
                _ => conn.yaw = facing,
            }
            // The crouch (PD_W0033): cosmetic, read into the pose other
            // players are told (`PerConnection::pose`) and nothing else. The
            // crouch's slower walk is the client's shorter direction.
            conn.crouching = crouching;
            // The jump (docs/design/standing_on_scenery.md): the flag's
            // rising edge asks the movement step for one, which takes it only
            // from a body that could jump (`jump_wanted`); nothing here moves
            // the body, and nothing here cues peers: the movement step relays
            // a jump it took (`PerConnection::take_jump_relay`).
            conn.note_move_jump(jumping);
            Outcome::Continue
        }

        ClientWorldMsg::CastStartBroadcast {
            spell_name,
            duration,
        } => {
            if !conn.ready {
                return Outcome::Continue;
            }
            // A stunned or mesmerized caster starts no bar (review of the
            // active skills, 2026-10-19): the CastSpell gate refused only a
            // release inside the stun, so a bar begun under one and released
            // after it went through. Private, as the global cooldown's refusal.
            let cc_reason = if super::buffs::is_stunned(&conn.active_buffs) {
                Some("You are stunned.")
            } else if super::buffs::is_mezzed(&conn.active_buffs) {
                Some("Mesmerized.")
            } else {
                None
            };
            if let Some(reason) = cc_reason {
                let caster = conn.char_id as u64;
                fan_out_cast_fail(server, &[client_id], caster, reason.to_string());
                fan_out_mana_update(server, &[client_id], caster, conn.mp, conn.max_mp);
                return Outcome::Continue;
            }
            // The global cooldown (spell batch step 4): a timed cast that
            // would START inside it is refused here, before any bar runs,
            // so the caster loses no cast time; nothing is cached, so a
            // CastSpell sent anyway fails the cast-time gate. Private: no
            // peer has drawn a bar yet. The client spent its mana at the
            // start, so the true value goes with the refusal. Songs are
            // exempt; an unknown spell is left to the CastSpell gate.
            let known = super::spells::lookup(&spell_name);
            let song = known.is_some_and(|s| s.is_song);
            if !song {
                if let Some(until) = conn.gcd_until {
                    if now < until {
                        tracing::info!(
                            caster = conn.char_id,
                            spell = %spell_name,
                            remaining_ms = until.duration_since(now).as_millis(),
                            "CastStart refused — inside the global cooldown"
                        );
                        let caster = conn.char_id as u64;
                        fan_out_cast_fail(
                            server,
                            &[client_id],
                            caster,
                            "You cannot cast again yet.".to_string(),
                        );
                        fan_out_mana_update(server, &[client_id], caster, conn.mp, conn.max_mp);
                        return Outcome::Continue;
                    }
                }
            }
            // The fizzle (the EQ parity audit, 2026-10-20), rolled as EQ
            // rolled it: at the cast's start, before any bar, on the casting
            // skill against the spell's level. A fizzle burns a quarter of
            // the mana, starts the gem's refresh (the global cooldown; P99's
            // spell pages list a 2.25 s "fizzle time"), caches no bar and
            // trains nothing. Private, as the refusals above. An instant
            // spell has no CastStart and rolls at its CastSpell instead.
            if let Some(spell) = known {
                if conn.fizzles && super::cast_gate::roll_fizzle(conn, spell) {
                    let burned = super::cast_gate::fizzle_mana(spell.mana_cost, conn.mp);
                    conn.mp -= burned;
                    conn.gcd_until = Some(now + super::GLOBAL_COOLDOWN);
                    conn.cast_spell_name.clear();
                    conn.cast_total_duration = 0.0;
                    conn.cast_set_at = None;
                    super::regen::mark_dirty(conn);
                    tracing::info!(
                        caster = conn.char_id,
                        spell = %spell_name,
                        burned,
                        "CastStart fizzled"
                    );
                    let caster = conn.char_id as u64;
                    fan_out_cast_fail(
                        server,
                        &[client_id],
                        caster,
                        super::cast_gate::FIZZLE_LINE.to_string(),
                    );
                    fan_out_mana_update(server, &[client_id], caster, conn.mp, conn.max_mp);
                    return Outcome::Continue;
                }
            }
            // The cache keeps the client's name for the cast-time gate, which
            // refuses an unknown spell in its own words; the bar's length is
            // the server's own cast time (the late-joiner seed reads it), 0
            // for a spell the server does not know.
            conn.cast_spell_name = spell_name.clone();
            conn.cast_total_duration = known.map_or(0.0, |s| s.cast_time);
            conn.cast_set_at = Some(now);
            // Track 17.2 — snapshot the caster's position so the
            // CastSpell gate can reject movement-during-cast forgeries.
            conn.cast_start_pos = conn.pos;
            // Casting stands you, as a swing does (spell batch step 0): the
            // seated regen rate does not run under a cast bar.
            conn.is_sitting = false;
            // The relay carries the server's numbers, not the client's (the
            // client-authority audit, Phase 4): peers' bars used to be drawn
            // from whatever name and duration the client wrote, so a modified
            // client could put any string on every screen in view and stretch
            // or shrink its bar at will (and a non-finite duration was never
            // checked). Only a spell the server knows is relayed, under its
            // own name and at its own cast time; an honest client sent that
            // number already. A mismatch marks a modified client, at debug.
            let Some(spell) = known else {
                return Outcome::Continue;
            };
            if !duration.is_finite() || (duration - spell.cast_time).abs() > 0.01 {
                tracing::debug!(
                    caster = conn.char_id,
                    spell = %spell_name,
                    client_duration = duration,
                    server_cast_time = spell.cast_time,
                    "CastStart duration differs from the server's; the server's is relayed"
                );
            }
            Outcome::CastStartFanOut {
                spell_name: spell.name.clone(),
                duration: spell.cast_time,
            }
        }

        ClientWorldMsg::CastCompleteBroadcast { spell_name } => {
            if !conn.ready {
                return Outcome::Continue;
            }
            conn.cast_spell_name.clear();
            conn.cast_total_duration = 0.0;
            conn.cast_set_at = None;
            // Relayed only for a spell the server knows, under its own name
            // (the CastStart rule above).
            match super::spells::lookup(&spell_name) {
                Some(spell) => Outcome::CastCompleteFanOut {
                    spell_name: spell.name.clone(),
                },
                None => Outcome::Continue,
            }
        }

        ClientWorldMsg::HitBroadcast {
            target,
            amount,
            crit,
            dmg_type,
        } => {
            // A client-made Hit, Miss or Evade is fiction: every real one comes
            // from the server's own combat (Attack, spells, mobs). Relayed
            // freely, these put forged combat text on every screen, and since
            // a Hit stands its target's client (the seated-combat rule), a
            // forged one could stand another player up, ending their seated
            // regen and their /camp. Only the Test Panel sends them, so they
            // are dev commands: gated and audited, ignored for anyone else.
            if !conn.ready || !conn.can_use_dev_cmds() {
                return Outcome::Continue;
            }
            let args = format!("target={target} amount={amount} crit={crit}");
            if !dev_cmd_allowed(server, conn, client_id, now, "hit_broadcast", args) {
                return Outcome::Continue;
            }
            Outcome::HitFanOut {
                target,
                amount,
                crit,
                dmg_type,
            }
        }

        ClientWorldMsg::MissBroadcast { target } => {
            // Dev-only, as HitBroadcast above.
            if !conn.ready || !conn.can_use_dev_cmds() {
                return Outcome::Continue;
            }
            if !dev_cmd_allowed(
                server,
                conn,
                client_id,
                now,
                "miss_broadcast",
                format!("target={target}"),
            ) {
                return Outcome::Continue;
            }
            Outcome::MissFanOut { target }
        }

        ClientWorldMsg::EvadeBroadcast { target } => {
            // Dev-only, as HitBroadcast above.
            if !conn.ready || !conn.can_use_dev_cmds() {
                return Outcome::Continue;
            }
            if !dev_cmd_allowed(
                server,
                conn,
                client_id,
                now,
                "evade_broadcast",
                format!("target={target}"),
            ) {
                return Outcome::Continue;
            }
            Outcome::EvadeFanOut { target }
        }

        ClientWorldMsg::SetTarget { target_id } => {
            // Track 22.H — peer target broadcast. The local client
            // fires this whenever the player retargets so peers can
            // render the target-of-target frame for tracked remote
            // players. Server reuses the existing EntityTarget
            // ServerWorldMsg variant (already used by enemy AI).
            if !conn.ready {
                return Outcome::Continue;
            }
            conn.current_target = target_id;
            Outcome::PlayerTargetFanOut { target: target_id }
        }

        ClientWorldMsg::DeathBroadcast => {
            if !conn.ready {
                return Outcome::Continue;
            }
            // A dev command since 2026-10-23 (docs/design/server_fall_damage.md,
            // slice 0). Online every honest death is already the server's: HP
            // only falls on the server, and the per-tick death sweep kills at
            // zero, so an honest client's send arrives after `death_processed`
            // is set and stops at the check below without writing an audit
            // row. The one honest sender of a fresh death is the Test Panel's
            // Trigger Death, a GM tool. Ungated, this was an instant death on
            // demand: a free trip to the bind point and a wipe of every mob's
            // hate (housekeeping audit B1).
            if conn.death_processed {
                return Outcome::Continue;
            }
            if !dev_cmd_allowed(
                server,
                conn,
                client_id,
                now,
                "death_broadcast",
                format!("hp={}", conn.hp),
            ) {
                return Outcome::Continue;
            }
            super::progression::kill_player(server, conn);
            conn.death_processed = true;
            Outcome::DeathFanOut
        }

        ClientWorldMsg::GrantQuestXp { amount } => {
            // DEV-ONLY as of PD_W0023 (same gate as HealSelf): this message lets
            // the client name a raw XP amount, which as a normal gameplay path
            // was the single worst exploit on the wire — one forged packet was
            // an instant level cap. Real quest turn-ins now go through
            // `CompleteQuest` (server-authored reward). This survives only for
            // the Test Panel leveling buttons ("Level Up" / "Grant 250 XP").
            if !conn.ready
                || amount <= 0
                || !dev_cmd_allowed(
                    server,
                    conn,
                    client_id,
                    now,
                    "grant_xp",
                    format!("amount={amount}"),
                )
            {
                return Outcome::Continue;
            }
            tracing::info!(char_id = conn.char_id, amount, "dev quest xp grant");
            super::progression::award_xp(server, conn, amount);
            Outcome::Continue
        }

        ClientWorldMsg::CompleteQuest { quest_id } => {
            if !conn.ready || !quest_id_well_formed(&quest_id) {
                return Outcome::Continue;
            }
            // Validated + awarded in the tick loop (needs the DB pool to record
            // the completion BEFORE granting, so a crash can't leave a paid
            // quest replayable after relog).
            Outcome::CompleteQuestIntent {
                responder: conn.char_id as u64,
                quest_id,
            }
        }

        // ── PD_W0028 — trade window. Thin conversions to intents; the
        //    tick apply phase owns the TradeManager and both inventories,
        //    so every real check lives there. The dead-state whitelist
        //    above already refuses all of these while dead. ──
        ClientWorldMsg::TradeRequest { target_id } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::TradeRequestIntent {
                requester: conn.char_id as u64,
                target: target_id,
            }
        }
        ClientWorldMsg::TradeOfferItem {
            window_slot,
            from_location,
            from_slot,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::TradeOfferItemIntent {
                owner: conn.char_id as u64,
                window_slot,
                from_location,
                from_slot,
            }
        }
        ClientWorldMsg::TradeRetrieveItem { window_slot } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::TradeRetrieveItemIntent {
                owner: conn.char_id as u64,
                window_slot,
            }
        }
        ClientWorldMsg::TradeOfferCoins { coins } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            let Some(coins) = client_coin_amount(conn, coins, "TradeOfferCoins") else {
                return Outcome::Continue;
            };
            Outcome::TradeOfferCoinsIntent {
                owner: conn.char_id as u64,
                coins,
            }
        }
        ClientWorldMsg::TradeAccept => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::TradeAcceptIntent {
                owner: conn.char_id as u64,
            }
        }
        ClientWorldMsg::TradeCancel => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::TradeCancelIntent {
                owner: conn.char_id as u64,
            }
        }

        ClientWorldMsg::AcceptQuest {
            quest_id,
            giver_id: _,
        } => {
            // PD_W0024 — validated in the tick loop (needs the quest table +
            // the connection's active/completed sets + the DB pool to persist
            // the zeroed progress row). giver_id is scaffold-era: NPCs aren't
            // server entities yet, so there's nothing to validate it against.
            if !conn.ready || !quest_id_well_formed(&quest_id) {
                return Outcome::Continue;
            }
            Outcome::AcceptQuestIntent {
                responder: conn.char_id as u64,
                quest_id,
            }
        }

        ClientWorldMsg::AbandonQuest { quest_id } => {
            if !conn.ready || !quest_id_well_formed(&quest_id) {
                return Outcome::Continue;
            }
            Outcome::AbandonQuestIntent {
                responder: conn.char_id as u64,
                quest_id,
            }
        }

        ClientWorldMsg::EquipUpdate { armor } => {
            // Track 14.2 — deprecated. The server now derives
            // `equipped_armor` (and stat / max-HP / max-MP bonuses)
            // from the registry via `inventory::recompute_equipped_stats`
            // whenever the equipment map changes. Old clients still
            // send this; we log + ignore. A later track removes it
            // from the wire entirely.
            if !conn.ready {
                return Outcome::Continue;
            }
            tracing::debug!(
                char_id = conn.char_id,
                client_armor_claim = armor,
                server_armor = conn.equipped_armor,
                "EquipUpdate received — ignored (server-derived since Track 14.2)"
            );
            Outcome::Continue
        }

        ClientWorldMsg::PvpToggle { on } => {
            if !conn.ready {
                return Outcome::Continue;
            }
            tracing::info!(char_id = conn.char_id, on, "dev PvP override toggled");
            // The toggler's line is the server's, said when the flag is set
            // (the client used to print its own the moment the command was
            // typed, connected or not). Off takes its time (`tick/pvp.rs`),
            // and asking again does not begin it again.
            if on {
                conn.pvp_override_on = true;
                conn.pvp_off_at = None;
                send_system_line(server, client_id, "PvP override: on");
            } else if conn.pvp_override_on {
                conn.pvp_off_at.get_or_insert(now + PVP_OFF_AFTER);
                let at = goes_off_at(conn).unwrap_or(now);
                let left = at.saturating_duration_since(now).as_secs_f32().ceil();
                let line = format!("PvP override: off in {left} seconds");
                send_system_line(server, client_id, &line);
            } else {
                send_system_line(server, client_id, "PvP override: off");
            }
            Outcome::Continue
        }

        ClientWorldMsg::SetAutosplit { on } => {
            if !conn.ready {
                return Outcome::Continue;
            }
            // The toggler is told by the server, whether or not the flag
            // moved, so a repeated `/autosplit on` still answers.
            send_system_line(
                server,
                client_id,
                if on {
                    "Auto-split loot: on"
                } else {
                    "Auto-split loot: off"
                },
            );
            // No-op for the group when the flag is unchanged: no notice for
            // a setting that didn't actually move.
            if conn.autosplit == on {
                return Outcome::Continue;
            }
            conn.autosplit = on;
            tracing::info!(char_id = conn.char_id, on, "autosplit toggled");
            Outcome::AutosplitNoticeIntent {
                char_id: conn.char_id as u64,
                on,
            }
        }

        ClientWorldMsg::DevSpawnMob {
            name,
            level,
            hp,
            dmg,
            speed,
            aggro,
        } => {
            // Same dev gate as HealSelf/DamageSelf: silently ignored unless the
            // server runs with PD_DEV_CMDS=1. Spawns a REAL world mob ~3m in
            // front of the requester (Godot forward = -Z rotated by yaw), so
            // Test Panel spawns behave like authored camp mobs: server combat,
            // XP, loot, corpse, quest kill credit.
            if !conn.in_world || !conn.can_use_dev_cmds() {
                return Outcome::Continue;
            }
            // Name hygiene: the client's quest matcher is a bidirectional
            // substring test, so an empty / 1-char name would tick every kill
            // objective. Require a real name; cap length against absurd payloads.
            let name = name.trim().to_string();
            if name.len() < 2 || name.len() > 64 {
                return Outcome::Continue;
            }
            // Warder-template names are keyed by exact string ("Wolf"): a wild
            // spawn with that name, once charmed, would arm the free
            // warder-respawn loop for any class on its death. Spawn something
            // else (the Test Panel uses "Grey Wolf").
            if super::pet_templates::is_warder_template(&name) {
                return Outcome::Continue;
            }
            // f32::clamp propagates NaN — a NaN hp would make an unkillable mob
            // (hp <= 0.0 is false for NaN) and NaN speed/pos would poison the
            // AOI grid. Reject non-finite payloads outright.
            if !hp.is_finite() || !speed.is_finite() || !aggro.is_finite() {
                return Outcome::Continue;
            }
            let hp = hp.clamp(1.0, 1_000_000.0);
            // If the requested name is a known named mob, ignore the client's
            // stat numbers entirely and rebuild the template from the server's
            // own table. Two reasons. It is what makes the existing Test Panel
            // spawn a REAL named mob (enrage, guaranteed drops) with no wire
            // change: the client already sends the display name, so the id can
            // be recovered here. And it is strictly less trusting — the client
            // currently hands over six numbers the server takes at face value,
            // whereas a named mob is now defined entirely server-side.
            // (What it takes from its camp, its faction, alignment and whom
            // it helps, is set below, once the command is let through.)
            let named_dev = super::named::resolve_for_dev_spawn(&name);
            let mut mob = match named_dev {
                Some(n) => super::zones::MobTemplate {
                    // from_spawn applies the multipliers, so these are the
                    // client's enemy-scene BASE values, not the scaled ones the
                    // Test Panel computes locally. Passing pre-scaled numbers
                    // here would multiply them twice.
                    name: n.display_name.clone(),
                    level: n.level,
                    hp: super::named::SCENE_BASE_HP,
                    dmg: super::named::SCENE_BASE_DMG,
                    xp: 0,
                    speed: super::named::SCENE_BASE_SPEED,
                    aggro: super::named::SCENE_BASE_AGGRO,
                    leash: None,
                    melee_range: None,
                    attack_interval: None,
                    named_id: Some(n.id.clone()),
                    faction: None,
                    alignment: None,
                    faction_hit: None,
                    opens_doors: None,
                    assist: None,
                },
                None => super::zones::MobTemplate {
                    name,
                    level: level.clamp(1, 99),
                    hp,
                    dmg: dmg.max(0),
                    xp: 0, // legacy field; kill XP derives from level
                    speed: speed.clamp(0.0, 20.0),
                    aggro: aggro.clamp(0.0, 50.0),
                    leash: None,
                    melee_range: None,
                    attack_interval: None,
                    named_id: None,
                    faction: None,
                    alignment: None,
                    faction_hit: None,
                    opens_doors: None,
                    assist: None,
                },
            };
            let pos = super::connection::Vec3f {
                x: conn.pos.x - conn.yaw.sin() * 3.0,
                y: conn.pos.y,
                z: conn.pos.z - conn.yaw.cos() * 3.0,
            };
            let audit_args = format!(
                "name={:?} level={} hp={} dmg={} speed={} aggro={} pos={:.1},{:.1}",
                mob.name, mob.level, mob.hp, mob.dmg, mob.speed, mob.aggro, pos.x, pos.z
            );
            if !dev_cmd_allowed(server, conn, client_id, now, "dev_spawn_mob", audit_args) {
                return Outcome::Continue;
            }
            // A dev spawn of a mob a camp also spawns carries the camp's
            // faction and alignment, so a GM can test a kill's hits on a
            // spawned mob, and helps its own kind as the camp's does
            // (`entity/assist.rs`); anything else moves no standing and helps
            // nobody. Looked up once, and only for a command that is let
            // through: the lookup reads both zone tables.
            if let Some(camp) = super::zones::camp_mob(&mob.name, mob.named_id.as_deref()) {
                mob.faction = camp.faction;
                mob.alignment = camp.alignment;
                mob.assist = camp.assist;
            }
            tracing::info!(
                char_id = conn.char_id,
                mob = %mob.name,
                level = mob.level,
                "dev spawn mob"
            );
            Outcome::DevSpawnMobIntent { pos, mob }
        }

        ClientWorldMsg::DevDespawnEnemies => {
            // Same gate and audit as DevSpawnMob: a plain account's request is
            // ignored silently and writes nothing (a reply would tell it
            // whether dev commands are on).
            if !conn.in_world || !conn.can_use_dev_cmds() {
                return Outcome::Continue;
            }
            let pos = conn.pos;
            let audit_args = format!("pos={:.1},{:.1}", pos.x, pos.z);
            if !dev_cmd_allowed(
                server,
                conn,
                client_id,
                now,
                "dev_despawn_enemies",
                audit_args,
            ) {
                return Outcome::Continue;
            }
            Outcome::DevDespawnEnemiesIntent {
                requester: client_id,
                pos,
            }
        }

        ClientWorldMsg::DevFling { height } => {
            // The same gate and audit as the other dev commands. The height is
            // checked before anything is recorded or moved: only a finite one
            // in (0, MAX_FLING_HEIGHT] reaches a position (rule A3), and the
            // dead are not flung (no row for a command that would do nothing).
            if !conn.in_world || !conn.can_use_dev_cmds() {
                return Outcome::Continue;
            }
            // Nor is anyone flung out of a seat (a fall begun from a vehicle
            // could be steered onto a perch): get off first.
            if !(height.is_finite() && height > 0.0 && height <= MAX_FLING_HEIGHT)
                || conn.hp <= 0.0
                || conn.death_processed
                || conn.aboard.is_some()
            {
                return Outcome::Continue;
            }
            if !dev_cmd_allowed(
                server,
                conn,
                client_id,
                now,
                "dev_fling",
                format!("height={height:.1}"),
            ) {
                return Outcome::Continue;
            }
            Outcome::DevFlingIntent {
                requester: client_id,
                height,
            }
        }

        // ── The server-held spell bar (client-authority audit fix 5) ──
        // The rules are spell_gems.rs; these arms only apply them. A refusal
        // answers with a line and the true bar, so a client that drifted is
        // put right.
        ClientWorldMsg::MemorizeStart { gem, spell_name } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            conn.memorize_pending = None;
            if !conn.is_sitting {
                send_refusal(server, client_id, "You must be sitting to memorize spells.");
                return Outcome::Continue;
            }
            match super::spell_gems::check_gem(conn, gem as i32, &spell_name) {
                Ok(_) => conn.memorize_pending = Some((gem as i32, spell_name, now)),
                Err(line) => {
                    send_refusal(server, client_id, line);
                    send_spell_gems(server, client_id, conn);
                }
            }
            Outcome::Continue
        }

        ClientWorldMsg::MemorizeFinish => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            let Some((gem, spell_name, began)) = conn.memorize_pending.take() else {
                return Outcome::Continue;
            };
            // Seated the whole way: sitting now, and not stood up and sat
            // down again since the memorize began.
            let seated_throughout = conn.is_sitting && conn.sat_at.is_some_and(|t| t <= began);
            let ran = now.duration_since(began).as_secs_f32();
            let refusal = if !seated_throughout {
                Some("You stop memorizing.")
            } else if ran
                < super::spell_gems::MEMORIZE_SECS - super::spell_gems::MEMORIZE_GRACE_SECS
            {
                Some("You have not finished memorizing.")
            } else {
                None
            };
            if let (Some(line), _) | (None, Err(line)) = (
                refusal,
                super::spell_gems::check_gem(conn, gem, &spell_name),
            ) {
                tracing::info!(char_id = conn.char_id, gem, spell = %spell_name, ran, line, "memorize refused");
                send_refusal(server, client_id, line);
                send_spell_gems(server, client_id, conn);
                return Outcome::Continue;
            }
            // Memorizing is free, as in EQ: the mana is paid when the spell is
            // cast (user, 2026-10-26; it used to cost half the spell's mana).
            conn.spell_gems.insert(gem, spell_name.clone());
            conn.spell_gems_seeded = true;
            tracing::info!(char_id = conn.char_id, gem, spell = %spell_name, "spell memorized");
            send_spell_gems(server, client_id, conn);
            spell_gems_changed(conn)
        }

        ClientWorldMsg::ForgetSpell { gem } => {
            if !conn.in_world || gem as i32 >= super::spell_gems::GEM_COUNT {
                return Outcome::Continue;
            }
            // An empty gem has nothing in it to forget, and nothing to write
            // down in the middle of everybody's tick.
            if conn.spell_gems.remove(&(gem as i32)).is_none() {
                return Outcome::Continue;
            }
            conn.spell_gems_seeded = true;
            send_spell_gems(server, client_id, conn);
            spell_gems_changed(conn)
        }

        ClientWorldMsg::SeedSpellGems { gems } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            // Once only, and only for a character the server holds no bar
            // for: a second seed would be a free memorize of anything.
            if conn.spell_gems_seeded {
                send_spell_gems(server, client_id, conn);
                return Outcome::Continue;
            }
            let offered = gems.len();
            let taken = super::spell_gems::seed(conn, &gems);
            conn.spell_gems_seeded = true;
            tracing::info!(
                char_id = conn.char_id,
                offered,
                taken,
                "spell bar seeded from the client's copy"
            );
            send_spell_gems(server, client_id, conn);
            spell_gems_changed(conn)
        }

        ClientWorldMsg::DamageSelf { amount } => {
            if !conn.in_world
                || conn.hp <= 0.0
                || !dev_cmd_allowed(
                    server,
                    conn,
                    client_id,
                    now,
                    "damage_self",
                    format!("amount={}", amount.max(0)),
                )
            {
                return Outcome::Continue;
            }
            let delta = amount.max(0) as f32;
            conn.hp = (conn.hp - delta).max(0.0);
            super::regen::mark_dirty(conn);
            tracing::info!(
                char_id = conn.char_id,
                amount = delta,
                new_hp = conn.hp,
                "dev damage self"
            );
            Outcome::Continue
        }

        ClientWorldMsg::HealSelf { amount } => {
            if !conn.in_world
                || !dev_cmd_allowed(
                    server,
                    conn,
                    client_id,
                    now,
                    "heal_self",
                    format!("amount={}", amount.max(0)),
                )
            {
                return Outcome::Continue;
            }
            let delta = amount.max(0) as f32;
            conn.hp = (conn.hp + delta).min(conn.max_hp);
            // The Test Panel "Full Heal" dev button backs this message;
            // restore MP + stamina too. These are server-authoritative, so a
            // client-only set leaves the server's mp drained and casts keep
            // rejecting — this is the only path that actually tops mana off.
            // mark_dirty fans HealthUpdate / ManaUpdate / StaminaUpdate.
            conn.mp = conn.max_mp;
            conn.stamina = conn.max_stamina;
            super::regen::mark_dirty(conn);
            tracing::info!(
                char_id = conn.char_id,
                amount = delta,
                new_hp = conn.hp,
                "dev full restore (hp/mp/stamina)"
            );
            Outcome::Continue
        }

        ClientWorldMsg::GiveCoins {
            platinum,
            gold,
            silver,
            copper,
        } => {
            if !conn.in_world
                || !dev_cmd_allowed(
                    server,
                    conn,
                    client_id,
                    now,
                    "give_coins",
                    format!("p={platinum} g={gold} s={silver} c={copper}"),
                )
            {
                return Outcome::Continue;
            }
            // Exact per-tier credit, no reduction — a raw-copper grant must
            // stay raw copper (that's what makes it useful for encumbrance
            // testing). Negative grants allowed (dev drain), floored at 0.
            let before = conn.coins.total_copper();
            conn.coins.platinum = conn.coins.platinum.saturating_add(platinum).max(0);
            conn.coins.gold = conn.coins.gold.saturating_add(gold).max(0);
            conn.coins.silver = conn.coins.silver.saturating_add(silver).max(0);
            conn.coins.copper = conn.coins.copper.saturating_add(copper).max(0);
            conn.coins_dirty = true;
            // The ledger gets what the wallet really gained (the floor at 0
            // can make a drain smaller than asked).
            let gained = conn.coins.total_copper() - before;
            if gained != 0 {
                conn.ledger(super::ledger::coin_event(
                    super::ledger::ItemAction::GmCoins,
                    gained,
                    Some("gm".to_string()),
                ));
            }
            send_coins_update(server, client_id, conn.coins);
            tracing::info!(
                char_id = conn.char_id,
                platinum,
                gold,
                silver,
                copper,
                total_copper = conn.coins.total_copper(),
                "dev coin grant"
            );
            Outcome::Continue
        }

        ClientWorldMsg::BindAtCurrentLocation => {
            // Bind your soul here: this is where Respawn will put you. Dormant
            // wire variant until now (declared in PD_W0019's enum, never handled).
            // Gated on being alive and in-world so a corpse can't bind where it
            // fell, which would rebuild the death loop this feature exists to fix.
            // Proximity gate (dead-intents audit follow-through): binding
            // requires a Soul Binder nearby. Without it, a modified client
            // could bind at the bottom of a dungeon and respawn there — the
            // same death-loop the bind system exists to prevent, self-built.
            // When Bind Affinity gets a real server arm (the bind/PORT
            // sprint), the caster-class spell path will bind anywhere by
            // design; THIS arm is the NPC service and stays gated.
            if super::npcs::any_within_range("soul_binder", conn.pos).is_none() {
                tracing::info!(
                    char_id = conn.char_id,
                    pos = ?conn.pos,
                    "BindAtCurrentLocation refused — no soul binder within range"
                );
                send_refusal(server, client_id, "There is no soul binder here.");
                return Outcome::Continue;
            }
            if !conn.in_world || conn.death_processed || conn.hp <= 0.0 {
                // Highest consequence of any refusal on the list. The client
                // prints "Your soul is bound to this place." unconditionally, so
                // a player who binds as a corpse believes they have a bind point
                // and does not — quietly rebuilding the death loop this whole
                // feature exists to close.
                tracing::info!(
                    char_id = conn.char_id,
                    "BindAtCurrentLocation refused — cannot bind while dead"
                );
                send_refusal(server, client_id, "You can't bind your soul while dead.");
                return Outcome::Continue;
            }
            let pos = conn.pos.into_tuple();
            conn.bind = Some(crate::db::BindPoint { pos });
            tracing::info!(
                char_id = conn.char_id,
                x = pos.0,
                y = pos.1,
                z = pos.2,
                "bind point set"
            );
            // Confirm the success too. There was no bind confirmation message at
            // all, which is exactly why the client had to guess on both branches.
            send_refusal(server, client_id, "Your soul is bound to this place.");
            Outcome::BindIntent {
                char_id: conn.char_id,
                zone: conn.zone.clone(),
                pos,
            }
        }

        ClientWorldMsg::Respawn => {
            // Only a DEAD player awaiting respawn may respawn. `death_processed`
            // is set by the death path (the tick death sweep or the DeathBroadcast
            // handler) alongside `hp = 0`, and is cleared below. Gating on it closes
            // exploit-audit finding 3 — a LIVING client spamming Respawn to floor
            // its HP at 25% for near-invulnerability — and also stops a Respawn from
            // racing the death sweep to skip the death penalty. A living player has
            // `death_processed == false`, so their Respawn is a silent no-op.
            if !conn.ready || !conn.death_processed {
                return Outcome::Continue;
            }
            // The dying client's local respawn timer elapsed. Reset
            // resources to the weakened post-respawn levels (matching
            // autoloads/player_death.gd's 25% / 25% / 50% multipliers
            // so the client's local set_hp doesn't immediately diverge
            // from the server's view). Sub-task 3 lifts the timer +
            // multipliers fully server-side. mark_dirty forces a
            // fan-out on the next regen tick so peer RemotePlayer
            // bars stand back up.
            conn.hp = conn.max_hp * 0.25;
            conn.mp = conn.max_mp * 0.25;
            conn.stamina = conn.max_stamina * 0.50;
            conn.regen_hp_acc = 0.0;
            conn.regen_mp_acc = 0.0;
            conn.regen_stamina_acc = 0.0;
            // Slice 0: the player is alive again, so the death sweep should
            // process the next death afresh.
            conn.death_processed = false;
            conn.dead_refusal_told = false;
            super::regen::mark_dirty(conn);
            // Move them to their bind point. Until now Respawn only restored
            // resources and left position untouched — and since the SERVER owns
            // position, the client's own attempt to move the player was
            // immediately overridden by the next Position fan-out. The result was
            // that you always woke up exactly where you died, beside whatever
            // killed you (first external tester, 2026-08-11: died, respawned,
            // died again 20 s later). An unbound character falls back to the
            // starter spawn rather than staying put.
            let dest = conn
                .bind
                .map(|b| super::connection::Vec3f::from_tuple(b.pos))
                .unwrap_or(super::STARTER_SPAWN);
            // Mutating pos makes `is_dirty_for_persist()` true on its own, so the
            // next checkpoint writes the bind location rather than leaving the DB
            // pointing at the death site. The respawn lands standing (fall.rs).
            conn.teleport_to(dest);
            Outcome::RespawnTeleport { pos: dest }
        }

        ClientWorldMsg::BuffSnapshotBroadcast { buffs: _ } => {
            // Track 6 sub-task 4a: server is now the source of truth
            // for buff state. The client's snapshot is ignored — the
            // server-originated fan-out from the buff tick (tick/buff_tick.rs, step 5a) is the
            // canonical signal. Variant kept for transitional builds;
            // sub-task 4b removes the wire variant entirely.
            Outcome::Continue
        }

        ClientWorldMsg::CastFailBroadcast { reason: _ } => {
            if !conn.ready {
                return Outcome::Continue;
            }
            if !conn.drop_cast() {
                return Outcome::Continue;
            }
            // The client's reason never reaches a screen (a peer only ends
            // the bar it drew; the caster is not among the recipients), so
            // the relay carries one fixed word instead of whatever the client
            // wrote (the CastStart rule above).
            Outcome::CastFailFanOut {
                reason: CAST_CANCELLED_RELAY.to_string(),
            }
        }

        ClientWorldMsg::Sit => {
            // Track 6: regen rate scales while seated. Movement (any Move
            // with non-zero direction) auto-stands the client via the
            // GDScript player; the server falls back to flipping the flag
            // off on movement integration too, in case the Stand intent
            // dropped on the wire.
            if !conn.ready {
                return Outcome::Continue;
            }
            // A swimmer sits too, afloat or down at any depth (Monsters and
            // Memories allows it; the user, 2026-12-17): a caster meditates
            // in the water, and with Enduring Breath under it. The seated
            // body holds its depth, a current still carries it, and drowning
            // stands it like any hit. (In a seat aboard a vehicle it is
            // refused by the aboard gate above. A seat in a boat counts as
            // sitting for `/camp`, and a camp from one saves the body in the
            // water where the boat lies, afloat with the air it has: the same
            // as quitting there, which is allowed. On a deck a body sits down
            // like anywhere, for `/camp` and for a spell to memorize; it
            // gives no seated regen there, `regen::sitting_bonus_applies`.)
            if !conn.is_sitting {
                conn.sat_at = Some(now);
            }
            conn.is_sitting = true;
            Outcome::Continue
        }

        ClientWorldMsg::Stand => {
            if !conn.ready {
                return Outcome::Continue;
            }
            conn.is_sitting = false;
            Outcome::Continue
        }

        ClientWorldMsg::Camp => {
            // Camp slice B — begin a voluntary sit-gated logout. Server is
            // authoritative on the gate; the client also pre-checks its sit
            // state for a fast rejection line, so a standing player normally
            // never reaches here. Reject silently if not seated, not ready, or
            // already camping. On accept, start the countdown and confirm to the
            // client so its display matches our clock; the per-tick camp sweep
            // (tick/camp.rs) drives cancel-on-stand/move/damage + completion.
            // A seat aboard a vehicle is a seat: a passenger may camp out of
            // a vehicle someone else drives (they come back at its set-down
            // spot: on the ground from the air, in the water from a boat). A
            // driver may too, while the vehicle holds:
            // steering is moving (the camp sweep cancels one that steers).
            if !conn.ready
                || !conn.seated_for_camp()
                || conn.steering()
                || conn.camp_since.is_some()
            {
                return Outcome::Continue;
            }
            conn.camp_since = Some(now);
            send_camp_update(server, client_id, super::CAMP_SECS.as_secs() as u32, true);
            Outcome::Continue
        }

        ClientWorldMsg::CancelCamp => {
            // Camp slice B — abort an in-progress countdown (e.g. the player
            // re-typed /camp or hit a cancel key). No-op if not camping; confirm
            // the clear so the client hides its countdown.
            if conn.camp_since.take().is_some() {
                send_camp_update(server, client_id, 0, false);
            }
            Outcome::Continue
        }

        ClientWorldMsg::Attack {
            target_id,
            weapon_path: _, // ignored — server derives the weapon from equipment
            is_offhand,
            dmg_type,
        } => {
            if !conn.in_world {
                // Pre-EnterWorld clients can't engage in combat; drop
                // silently rather than kick (lobby could race with
                // legitimate UI interactions).
                return Outcome::Continue;
            }
            // Track 6 sub-task 4d — Mez gates Attack; so does a stun.
            if super::buffs::is_mezzed(&conn.active_buffs)
                || super::buffs::is_stunned(&conn.active_buffs)
            {
                return Outcome::Continue;
            }
            Outcome::AttackIntent {
                attacker: conn.char_id as u64,
                target_id,
                is_offhand,
                dmg_type,
            }
        }

        ClientWorldMsg::UseSkill {
            skill_name,
            target_id,
        } => {
            // Active skills (client-authority audit item 6). Everything the
            // client used to decide for itself is checked here or in the
            // tick loop, and a refusal answers privately with SkillFail and
            // costs nothing: the client drops the cooldown it started.
            if !conn.in_world {
                return Outcome::Continue;
            }
            let Some(skill) = super::active_skills::lookup(&skill_name) else {
                send_skill_fail(
                    server,
                    client_id,
                    &skill_name,
                    "That skill isn't known here yet.",
                );
                return Outcome::Continue;
            };
            // The class the character acts as: a Paladin at Evil uses the
            // Fallen kit and loses the Paladin's (alignment.rs).
            let acting_class = conn.effective_class();
            if !skill.usable_by(&acting_class) {
                tracing::info!(user = conn.char_id, skill = %skill.name, class = %acting_class,
                    "UseSkill rejected — class");
                send_skill_fail(server, client_id, &skill.name, "You cannot use that skill.");
                return Outcome::Continue;
            }
            if super::buffs::is_stunned(&conn.active_buffs) {
                send_skill_fail(server, client_id, &skill.name, "You are stunned.");
                return Outcome::Continue;
            }
            if super::buffs::is_mezzed(&conn.active_buffs) {
                send_skill_fail(server, client_id, &skill.name, "Mesmerized.");
                return Outcome::Continue;
            }
            if super::active_skills::on_cooldown(
                conn.skill_cooldowns.get(&skill.name).copied(),
                now,
            ) {
                send_skill_fail(server, client_id, &skill.name, "You cannot use that yet.");
                return Outcome::Continue;
            }
            if conn.stamina < skill.stamina_cost {
                send_skill_fail(server, client_id, &skill.name, "You are too tired.");
                return Outcome::Continue;
            }
            Outcome::UseSkillIntent {
                user: conn.char_id as u64,
                skill_name: skill.name.clone(),
                target_id,
            }
        }

        ClientWorldMsg::StopSong => {
            // The Bard song rework: the server pulses the song, so stopping
            // it is this message (re-clicking the song, /stopsong). The
            // lingering effects run out on their own, as in EQ.
            if !conn.in_world {
                return Outcome::Continue;
            }
            if let Some(song) = conn.active_song.take() {
                conn.song_next_pulse_at = None;
                send_system_line(server, client_id, &format!("You stop singing {song}."));
                tracing::info!(singer = conn.char_id, %song, "song stopped");
            }
            Outcome::Continue
        }

        // ── Factions and alignment (2026-10-23) ──
        ClientWorldMsg::Consider { npc_id, target_id } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            // An NPC is static, so its con is answered here; a mob needs the
            // enemies map and goes to the tick. Anything else (a player, a
            // bag, an id that is nothing) gets one line, so a Consider is no
            // oracle for what an id is.
            if let Some(npc) = npc_id
                .as_deref()
                .and_then(super::npcs::lookup_by_id_or_name)
            {
                let level = conn.npc_faction_level(npc);
                send_system_line(
                    server,
                    client_id,
                    &super::factions::con_line(&npc.name, level),
                );
                return Outcome::Continue;
            }
            match target_id {
                Some(id) if IdKind::of(id) != IdKind::Player => Outcome::ConsiderIntent {
                    requester: client_id,
                    target_id: id,
                },
                _ => {
                    send_system_line(server, client_id, "You cannot consider that.");
                    Outcome::Continue
                }
            }
        }

        ClientWorldMsg::DevSetFaction {
            faction_id,
            standing,
        } => {
            // The GM faction panel's slider. Same gate and audit as
            // DevSpawnMob: a plain account's request is ignored silently and
            // writes nothing. Only the sender's OWN standing moves.
            if !conn.in_world || !conn.can_use_dev_cmds() || !standing.is_finite() {
                return Outcome::Continue;
            }
            let shown_id: String = faction_id.chars().take(40).collect();
            let audit_args = format!("faction={shown_id:?} standing={standing:.0}");
            if !dev_cmd_allowed(server, conn, client_id, now, "dev_set_faction", audit_args) {
                return Outcome::Continue;
            }
            let Some(faction) = super::factions::lookup(&faction_id) else {
                send_refusal(server, client_id, "No such faction.");
                return Outcome::Continue;
            };
            // The slider names the standing the NPCs see; the personal part
            // is what gets stored (the start modifier stays the table's).
            let start = super::factions::start_modifier(faction, &conn.race, &conn.class) as f32;
            let personal = (standing - start).clamp(
                -super::factions::STANDING_CAP,
                super::factions::STANDING_CAP,
            );
            conn.factions.insert(faction.id.clone(), personal);
            conn.factions_dirty = true;
            let shown = conn.faction_shown(faction);
            let level = super::factions::level_for(shown);
            send_faction_update(server, client_id, faction, shown);
            send_system_line(
                server,
                client_id,
                &format!(
                    "Your standing with {} is now {} ({}).",
                    faction.name,
                    shown as i32,
                    level.name()
                ),
            );
            tracing::info!(
                char_id = conn.char_id,
                faction = %faction.id,
                standing = shown,
                level = level.name(),
                "GM set own faction standing"
            );
            Outcome::Continue
        }

        ClientWorldMsg::GroupInvite { name } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::GroupInviteIntent {
                inviter: conn.char_id as u64,
                target_name: name,
            }
        }

        ClientWorldMsg::GroupAcceptInvite { from } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::GroupAcceptIntent {
                invitee: conn.char_id as u64,
                from,
            }
        }

        ClientWorldMsg::GroupLeave => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::GroupLeaveIntent {
                member: conn.char_id as u64,
            }
        }

        ClientWorldMsg::GroupKick { name } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::GroupKickIntent {
                leader: conn.char_id as u64,
                target_name: name,
            }
        }

        ClientWorldMsg::SetGroupLootMode { mode } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::SetGroupLootModeIntent {
                leader: conn.char_id as u64,
                mode,
            }
        }

        ClientWorldMsg::PassLeadership { new_leader } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::PassLeadershipIntent {
                leader: conn.char_id as u64,
                new_leader,
            }
        }

        ClientWorldMsg::CastSpell {
            spell_name,
            target_id,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            // Track 6 sub-task 4d — Silence and Mez gate CastSpell. Fan
            // a CastFail back so the caster's client can log "Silenced!"
            // and the local Spells cooldown / mana doesn't sit stuck.
            // The fan-out goes to every peer BUT the sender (it cancels the
            // bar they drew), so the caster gets a private copy here with the
            // mana they really have; without it a silenced or mesmerized
            // caster was never told and their bar sat spent (spell batch
            // step 0).
            let cc_reason = if super::buffs::is_silenced(&conn.active_buffs) {
                Some("Silenced.")
            } else if super::buffs::is_mezzed(&conn.active_buffs) {
                Some("Mesmerized.")
            } else if super::buffs::is_stunned(&conn.active_buffs) {
                Some("You are stunned.")
            } else {
                None
            };
            if let Some(reason) = cc_reason {
                if let Some(times) = conn.casts_refused.one_more(now) {
                    tracing::info!(
                        caster = conn.char_id,
                        spell = %spell_name,
                        reason,
                        times,
                        "cast rejected — crowd control"
                    );
                }
                let caster = conn.char_id as u64;
                fan_out_cast_fail(server, &[client_id], caster, reason.to_string());
                fan_out_mana_update(server, &[client_id], caster, conn.mp, conn.max_mp);
                // The others are told once, and only of a bar they have
                // drawn: every refusal went to everybody in the world.
                if !conn.drop_cast() {
                    return Outcome::Continue;
                }
                return Outcome::CastFailFanOut {
                    reason: reason.to_string(),
                };
            }
            // Track 10 — snapshot the cast cache state *now*, before
            // any CastCompleteBroadcast in the same batch wipes it.
            // Track 17.2 — also snapshot cast_start_pos for the
            // movement gate.
            let cast_name_at_dispatch = conn.cast_spell_name.clone();
            let cast_set_at_at_dispatch = conn.cast_set_at;
            let cast_start_pos_at_dispatch = conn.cast_start_pos;
            Outcome::CastSpellIntent {
                caster: conn.char_id as u64,
                spell_name,
                target_id,
                cast_name_at_dispatch,
                cast_set_at_at_dispatch,
                cast_start_pos_at_dispatch,
            }
        }

        ClientWorldMsg::LootItem { bag_id, slot } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::LootItemIntent {
                looter: conn.char_id as u64,
                bag_id,
                slot,
            }
        }

        ClientWorldMsg::LootAll { bag_id } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::LootAllIntent {
                looter: conn.char_id as u64,
                bag_id,
            }
        }

        ClientWorldMsg::LootToCursor { bag_id } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::LootToCursorIntent {
                looter: conn.char_id as u64,
                bag_id,
            }
        }

        ClientWorldMsg::ResurrectAccept { corpse_id, accept } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::ResurrectAcceptIntent {
                responder: conn.char_id as u64,
                corpse_id,
                accept,
            }
        }

        ClientWorldMsg::PetCommand { command, target_id } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::PetCommandIntent {
                owner: conn.char_id as u64,
                command,
                target_id,
            }
        }

        ClientWorldMsg::MoveItem {
            src_location,
            src_slot,
            dst_location,
            dst_slot,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::MoveItemIntent {
                owner: conn.char_id as u64,
                src_location,
                src_slot,
                dst_location,
                dst_slot,
            }
        }

        ClientWorldMsg::SplitStack {
            src_location,
            src_slot,
            dst_location,
            dst_slot,
            count,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::SplitStackIntent {
                owner: conn.char_id as u64,
                src_location,
                src_slot,
                dst_location,
                dst_slot,
                count,
            }
        }

        ClientWorldMsg::DropItem {
            location,
            slot,
            count,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::DropItemIntent {
                owner: conn.char_id as u64,
                location,
                slot,
                count,
            }
        }

        ClientWorldMsg::DestroyItem {
            location,
            slot,
            count,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::DestroyItemIntent {
                owner: conn.char_id as u64,
                location,
                slot,
                count,
            }
        }

        ClientWorldMsg::UseConsumable { slot } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            // SlotRef → wire `(location, slot)` tuple the apply phase
            // already understands. Equip-slot consumables aren't a
            // thing (no consumable is equippable) — reject early.
            let (location, slot_idx): (String, u32) = match slot {
                protocol::world::SlotRef::BaseSlot { idx } => ("base".to_string(), idx as u32),
                protocol::world::SlotRef::BagSlot { base, slot } => {
                    (format!("bag_{base}"), slot as u32)
                }
                // Eating from the hand (PD_W0029): the apply phase already
                // reads the cursor as a location, under the same hunger rules.
                protocol::world::SlotRef::Cursor => ("cursor".to_string(), 0),
                protocol::world::SlotRef::EquipSlot(_) => {
                    return Outcome::Continue;
                }
            };
            Outcome::UseConsumableIntent {
                owner: conn.char_id as u64,
                location,
                slot: slot_idx,
            }
        }

        ClientWorldMsg::EquipItem {
            src_location,
            src_slot,
            equip_slot,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::EquipItemIntent {
                owner: conn.char_id as u64,
                src_location,
                src_slot,
                equip_slot,
            }
        }

        ClientWorldMsg::UnequipItem {
            equip_slot,
            dst_location,
            dst_slot,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::UnequipItemIntent {
                owner: conn.char_id as u64,
                equip_slot,
                dst_location,
                dst_slot,
            }
        }

        ClientWorldMsg::BuyItem {
            vendor_id,
            item_name,
            qty,
        } => {
            if !conn.in_world || qty == 0 {
                return Outcome::Continue;
            }
            Outcome::BuyItemIntent {
                owner: conn.char_id as u64,
                vendor_id,
                item_name,
                qty,
            }
        }

        ClientWorldMsg::SellItem { slot, qty } => {
            if !conn.in_world || qty == 0 {
                return Outcome::Continue;
            }
            Outcome::SellItemIntent {
                owner: conn.char_id as u64,
                slot,
                qty,
            }
        }

        ClientWorldMsg::BankDepositCoins { coins } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            let Some(coins) = client_coin_amount(conn, coins, "BankDepositCoins") else {
                return Outcome::Continue;
            };
            Outcome::BankDepositIntent {
                owner: conn.char_id as u64,
                coins,
            }
        }

        ClientWorldMsg::BankWithdrawCoins { coins } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            let Some(coins) = client_coin_amount(conn, coins, "BankWithdrawCoins") else {
                return Outcome::Continue;
            };
            Outcome::BankWithdrawIntent {
                owner: conn.char_id as u64,
                coins,
            }
        }

        ClientWorldMsg::BankExchange {
            from_tier,
            to_tier,
            qty,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::BankExchangeIntent {
                owner: conn.char_id as u64,
                from_tier,
                to_tier,
                qty,
            }
        }

        ClientWorldMsg::BankStoreItem {
            src_location,
            src_slot,
            shared,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::BankStoreItemIntent {
                owner: conn.char_id as u64,
                src_location,
                src_slot,
                shared,
            }
        }

        ClientWorldMsg::BankWithdrawItem {
            shared,
            vault_slot,
            inner_slot,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::BankWithdrawItemIntent {
                owner: conn.char_id as u64,
                shared,
                vault_slot,
                inner_slot,
            }
        }

        ClientWorldMsg::BankMoveItem {
            shared,
            vault_slot,
            inner_slot,
            to_cursor,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::BankMoveItemIntent {
                owner: conn.char_id as u64,
                shared,
                vault_slot,
                inner_slot,
                to_cursor,
            }
        }

        ClientWorldMsg::UseDoor { door, open } => {
            if !conn.in_world || !conn.may_use_door(now) {
                return Outcome::Continue;
            }
            if super::buffs::is_stunned(&conn.active_buffs) {
                send_refusal(server, client_id, "You are stunned.");
                return Outcome::Continue;
            }
            if super::buffs::is_mezzed(&conn.active_buffs) {
                send_refusal(server, client_id, "You are mesmerized.");
                return Outcome::Continue;
            }
            Outcome::UseDoorIntent {
                user: client_id,
                door,
                open,
            }
        }

        ClientWorldMsg::GmCommand { line } => {
            // DEV/GM-ONLY (dev server via PD_DEV_CMDS, or a per-account GM),
            // like HealSelf / DevSpawnMob. Was ungated: the exploit audit's top
            // finding was that any in-world client could mint any registry item
            // free and persisted (also an unlimited coin source via vendor
            // resale). The gate closes that and still backs the Test Panel's
            // server-side item grants (dev server or GM account).
            if !conn.in_world || !conn.can_use_dev_cmds() {
                return Outcome::Continue;
            }
            // Parse `give <item name> [qty]`. Trailing integer = stack
            // count; multi-word names with spaces remain intact. Matches
            // the GDScript `/give` parser in hud.gd.
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("give ") {
                let mut tokens: Vec<&str> = rest.split_whitespace().collect();
                if tokens.is_empty() {
                    return Outcome::Continue;
                }
                let qty: u32 = if tokens.len() > 1 {
                    if let Ok(n) = tokens[tokens.len() - 1].parse::<u32>() {
                        tokens.pop();
                        n
                    } else {
                        1
                    }
                } else {
                    1
                };
                if qty == 0 {
                    return Outcome::Continue;
                }
                let item_name = tokens.join(" ");
                if item_name.is_empty() {
                    return Outcome::Continue;
                }
                let audit_args = format!("item={item_name:?} qty={qty}");
                if !dev_cmd_allowed(server, conn, client_id, now, "give", audit_args) {
                    return Outcome::Continue;
                }
                return Outcome::GmGiveIntent {
                    owner: conn.char_id as u64,
                    item_name,
                    qty,
                };
            }
            // `fly [m/s]` / `fly off`: GM flight
            // (docs/design/handoff_gm_flight.md). Everything is checked before
            // the audit row, so a row means the command ran: the speed (A3),
            // that the GM is alive (GmCommand is on the dead-state whitelist,
            // so this branch refuses the dead itself), and that a `fly off`
            // has a flight to end. One row per toggle, never per Move.
            let fly_arg = if trimmed == "fly" {
                Some("")
            } else {
                trimmed.strip_prefix("fly ").map(str::trim)
            };
            if let Some(arg) = fly_arg {
                let Some(speed) = parse_fly_arg(arg) else {
                    return Outcome::Continue;
                };
                if conn.hp <= 0.0 || conn.death_processed {
                    return Outcome::Continue;
                }
                // Nobody takes to the air out of a seat: a GM aboard a
                // vehicle gets off first (dropped before the audit row, like
                // the dead: a row means the command ran).
                if conn.aboard.is_some() {
                    return Outcome::Continue;
                }
                if speed.is_none() && !conn.is_flying() {
                    return Outcome::Continue;
                }
                let audit_args = match speed {
                    Some(s) => format!("speed={s:.1}"),
                    None => "off".to_string(),
                };
                if !dev_cmd_allowed(server, conn, client_id, now, "fly", audit_args) {
                    return Outcome::Continue;
                }
                return Outcome::FlyIntent {
                    requester: client_id,
                    speed,
                };
            }
            // Unknown gm sub-command — log and drop.
            tracing::info!(char_id = conn.char_id, %line, "unknown GmCommand");
            Outcome::Continue
        }

        // Vehicles (docs/design/vehicles.md in the client repo): taking a
        // seat and leaving one. The vehicle step decides both, where the
        // vehicles are; only an id in the vehicle range is passed on.
        ClientWorldMsg::Board { vehicle, seat } => {
            if !conn.in_world || IdKind::of(vehicle) != IdKind::Vehicle {
                return Outcome::Continue;
            }
            Outcome::BoardIntent {
                requester: client_id,
                vehicle,
                seat,
            }
        }
        ClientWorldMsg::Disembark => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::DisembarkIntent {
                requester: client_id,
            }
        }

        // The other ~30 ClientWorldMsg variants land in later tracks.
        // Unknown-but-decoded messages: ignore, don't kick. Unknown-and-
        // failed-to-decode messages don't reach here (decode error is
        // logged in tick/intake.rs).
        ClientWorldMsg::InspectPlayer { target_char_id } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            Outcome::InspectIntent { target_char_id }
        }

        ClientWorldMsg::Chat {
            channel,
            text,
            target_name,
        } => {
            if !conn.in_world {
                return Outcome::Continue;
            }
            // The integration harness's stand-in for an unknown bug (see
            // `Config::panic_probe`); never set on a running server.
            if conn.panic_probe.as_deref() == Some(text.as_str()) {
                panic!("panic probe: a chat line the harness armed");
            }
            // The client stops at the same cap, so this only bites on a forged
            // client (a hostile or buggy one could still try to flood).
            let trimmed = truncate_to_chars(text, MAX_CHAT_CHARS);
            Outcome::ChatFanOut {
                channel,
                text: trimmed,
                speaker: conn.name.clone(),
                target_name,
            }
        }

        _ => Outcome::Continue,
    }
}

/// Encode a Position broadcast for `conn`. Returned bytes can be cloned and
/// sent to multiple recipients per tick; the tick loop calls this once per
/// sender and reuses the bytes across the fan-out.
pub fn build_position_msg(conn: &PerConnection) -> Option<Vec<u8>> {
    let msg = ServerWorldMsg::Position {
        id: conn.char_id as u64,
        pos: Vec3 {
            x: conn.pos.x,
            y: conn.pos.y,
            z: conn.pos.z,
        },
        vel: Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        yaw: conn.yaw,
        sequence: conn.last_move_seq,
    };
    encode(&msg)
}

fn send_position(server: &mut RenetServer, client_id: ClientId, conn: &PerConnection) {
    if let Some(bytes) = build_position_msg(conn) {
        server.send_message(client_id, CHANNEL_POSITION, bytes);
    }
}

/// Send an EntitySpawn for `conn` to a single recipient. Used both for the
/// "new client → existing peers" and "existing peers → new client" sides of
/// the connection handshake fan-out, plus any future per-recipient AOI
/// transitions.
pub fn send_entity_spawn(server: &mut RenetServer, recipient_id: ClientId, conn: &PerConnection) {
    let msg = ServerWorldMsg::EntitySpawn {
        id: conn.char_id as u64,
        name: conn.name.clone(),
        race: conn.race.clone(),
        class: conn.class.clone(),
        level: conn.level.max(0) as u32,
        pos: Vec3 {
            x: conn.pos.x,
            y: conn.pos.y,
            z: conn.pos.z,
        },
        yaw: conn.yaw,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
    // The pose relay's newcomer rule: whoever is shown this player is told
    // the pose every other viewer holds, so a late arrival sees a seated
    // player seated. Here, so no site that shows a player can forget it.
    if conn.pose_told != protocol::world::Pose::Standing {
        send_player_pose(server, &[recipient_id], conn.char_id as u64, conn.pose_told);
    }
    // And someone aboard a vehicle is shown in their seat or on its deck
    // (vehicles): the place every other viewer holds, after the spawn. The
    // vehicle's own spawn went first (the caller's order; both are on the
    // ordered channel).
    if conn.aboard_told.is_some() {
        send_player_aboard(server, &[recipient_id], conn);
    }
}

/// Which vehicle and seat a player was last recorded as told to be in
/// (`PerConnection::aboard_told`; `None`: on foot again), and where they
/// stand when that is on its deck, to `recipients`: the player and the
/// players who can see them.
pub fn send_player_aboard(server: &mut RenetServer, recipients: &[ClientId], conn: &PerConnection) {
    if recipients.is_empty() {
        return;
    }
    let (vehicle, seat) = conn.aboard_told.unzip();
    let deck = conn
        .aboard
        .as_ref()
        .filter(|_| seat == Some(protocol::world::ON_DECK))
        .and_then(|a| a.on_deck());
    let msg = ServerWorldMsg::PlayerAboard {
        id: conn.char_id as u64,
        vehicle,
        seat: seat.unwrap_or(0),
        deck_pos: deck.map_or(
            Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            |d| Vec3 {
                x: d.pos.x,
                y: d.pos.y,
                z: d.pos.z,
            },
        ),
        deck_yaw: deck.map_or(0.0, |d| d.yaw),
    };
    let Some(bytes) = encode(&msg) else { return };
    for recipient in recipients {
        server.send_message(*recipient, CHANNEL_SYSTEM, bytes.clone());
    }
}

/// Who is aboard `vehicle`, told to one `viewer` it was just shown to where
/// view lines were crossed (the vehicle flew into their view, or they came
/// into view of it). A spawn carries no riders, and a client told a vehicle
/// is gone takes everyone off it. When the viewer and the vehicle crossed a
/// line in the same tick (the vehicle out of the viewer's old view and into
/// their new one), a rider the viewer never lost sight of was sent neither a
/// despawn nor a spawn of their own, and stood where they had been while the
/// vehicle flew on without them (the review of 2026-12-22). A rider the
/// viewer is not shown yet is told again with their own spawn; the client
/// keeps the place either way. Never the viewer's own place: that is theirs
/// by their own telling.
pub fn send_riders(
    server: &mut RenetServer,
    viewer: ClientId,
    vehicle: &super::vehicles::Vehicle,
    connections: &HashMap<ClientId, PerConnection>,
) {
    for cid in vehicle.occupants().filter(|cid| *cid != viewer) {
        let told = connections
            .get(&cid)
            .filter(|c| c.in_world && c.aboard_told.is_some_and(|(v, _)| v == vehicle.id));
        if let Some(rider) = told {
            send_player_aboard(server, &[viewer], rider);
        }
    }
}

/// Where a player on a vehicle's deck is, in the vehicle's frame, to
/// `recipients` (nothing for a player who is not on one). On the position
/// channel, like every other position: it may be lost, and the next one
/// replaces it.
pub fn send_passenger_position(
    server: &mut RenetServer,
    recipients: &[ClientId],
    conn: &PerConnection,
) {
    let Some((vehicle, body)) = conn
        .aboard
        .as_ref()
        .and_then(|a| Some((a.vehicle, a.on_deck()?)))
    else {
        return;
    };
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::PassengerPosition {
        id: conn.char_id as u64,
        vehicle,
        deck_pos: Vec3 {
            x: body.pos.x,
            y: body.pos.y,
            z: body.pos.z,
        },
        deck_yaw: body.yaw,
        sequence: conn.last_move_seq,
    };
    let Some(bytes) = encode(&msg) else { return };
    for recipient in recipients {
        server.send_message(*recipient, CHANNEL_POSITION, bytes.clone());
    }
}

/// A vehicle shown to `recipients`: when it is summoned in their view, when
/// it flies into it, when they walk into view of it, and when they enter the
/// world beside it. On the ordered channel, before the spawn of anyone
/// aboard.
pub fn send_vehicle_spawn(
    server: &mut RenetServer,
    recipients: &[ClientId],
    vehicle: &super::vehicles::Vehicle,
) {
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::VehicleSpawn {
        id: vehicle.id,
        kind: vehicle.kind.id.clone(),
        owner: vehicle.owner,
        pos: Vec3 {
            x: vehicle.pose.pos.x,
            y: vehicle.pose.pos.y,
            z: vehicle.pose.pos.z,
        },
        yaw: vehicle.pose.yaw,
    };
    let Some(bytes) = encode(&msg) else { return };
    for recipient in recipients {
        server.send_message(*recipient, CHANNEL_SYSTEM, bytes.clone());
    }
}

/// Where a vehicle is, to the players who can see it. On the position
/// channel, like every other position: it may be lost, and the next one
/// replaces it.
pub fn send_vehicle_position(
    server: &mut RenetServer,
    recipients: &[ClientId],
    vehicle: &super::vehicles::Vehicle,
) {
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::VehiclePosition {
        id: vehicle.id,
        pos: Vec3 {
            x: vehicle.pose.pos.x,
            y: vehicle.pose.pos.y,
            z: vehicle.pose.pos.z,
        },
        yaw: vehicle.pose.yaw,
        sequence: vehicle.sequence,
        driver_ack: vehicle.driver_ack,
    };
    let Some(bytes) = encode(&msg) else { return };
    for recipient in recipients {
        server.send_message(*recipient, CHANNEL_POSITION, bytes.clone());
    }
}

/// A player's pose to the players who can see them (the pose relay). Never
/// sent to the player themself.
pub fn send_player_pose(
    server: &mut RenetServer,
    recipients: &[ClientId],
    id: u64,
    pose: protocol::world::Pose,
) {
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::PlayerPose { id, pose };
    let Some(bytes) = encode(&msg) else { return };
    for recipient in recipients {
        server.send_message(*recipient, CHANNEL_SYSTEM, bytes.clone());
    }
}

/// Send an EntityDespawn for `entity_id` to a single recipient. Reliable
/// system channel so the despawn is guaranteed to arrive even if the
/// preceding Position broadcasts are dropped on the unreliable channel.
pub fn send_entity_despawn(server: &mut RenetServer, recipient_id: ClientId, entity_id: u64) {
    let msg = ServerWorldMsg::EntityDespawn { id: entity_id };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// Private `LootGranted` to a single recipient — the looter whose
/// `LootItem` / `LootAll` intent landed. The client adds the stack
/// to local inventory; what is left in the bag goes out separately
/// (`fanout::show_what_is_left`).
pub fn send_loot_granted(
    server: &mut RenetServer,
    recipient_id: ClientId,
    item_path: String,
    count: u32,
) {
    let msg = ServerWorldMsg::LootGranted { item_path, count };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0014 — private notice that a loot attempt was refused (wrong
/// group, or not this player's Round Robin turn). The client logs
/// `reason`.
pub fn send_loot_rejected(server: &mut RenetServer, recipient_id: ClientId, reason: String) {
    let msg = ServerWorldMsg::LootRejected { reason };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0014 — private one-line group notice (combat-log text) to a single
/// recipient. Used by the `/autosplit` toggle fan-out: whose coin is shared is
/// told once and never again, so it goes out while there is any room to speak
/// of (`NOTICE_ROOM`).
pub fn send_group_notice(server: &mut RenetServer, recipient_id: ClientId, text: String) {
    let msg = ServerWorldMsg::GroupNotice { text };
    send_with_room(server, &[recipient_id], &msg, &[], NOTICE_ROOM);
}

/// Track 6 sub-task 5 — forward a pending group invite to the
/// invitee. Sent on the reliable system channel; client shows an
/// accept/reject UI. Whether it was sent: somebody whose channel is full of
/// talk already (`TALK_ROOM`) is not asked, and the inviter is told so.
pub fn send_group_invited(
    server: &mut RenetServer,
    invitee_id: ClientId,
    from_id: u64,
    from_name: String,
) -> bool {
    let msg = ServerWorldMsg::GroupInvited { from_id, from_name };
    send_with_room(server, &[invitee_id], &msg, &[], TALK_ROOM)
}

/// Track 6 sub-task 5 — fan the current group roster to every online
/// member who has room for it (`SHOW_ROOM`; the others get it with everything
/// else they missed, `tick/fanout.rs::show_again`). Empty `members` Vec signals
/// the group ended (`fan_group_ended`), and is sent whatever the room: it is
/// told once.
pub fn fan_group_roster(
    server: &mut RenetServer,
    recipients: &[ClientId],
    group_id: u64,
    leader_id: u64,
    members: Vec<GroupMember>,
    loot_mode: u8,
) {
    let kept_free = if members.is_empty() { 0 } else { SHOW_ROOM };
    let msg = ServerWorldMsg::GroupRoster {
        group_id,
        leader_id,
        members,
        loot_mode,
    };
    send_with_room(server, recipients, &msg, &[], kept_free);
}

/// The roster rows for a group: each member still connected, with the level
/// and base class the server holds for them (PD_W0031). A member whose
/// connection is gone is left out, as before.
pub fn group_member_rows(
    connections: &HashMap<ClientId, PerConnection>,
    members: &[ClientId],
) -> Vec<GroupMember> {
    members
        .iter()
        .filter_map(|m| {
            connections.get(m).map(|c| GroupMember {
                id: *m,
                name: c.name.clone(),
                level: c.level.max(0) as u32,
                class: c.class.clone(),
            })
        })
        .collect()
}

/// Send group `gid`'s current roster to every member, then one shot of each
/// member's resource updates so the panel rows fill at once (playtest
/// 2026-08-27: rows build zeroed client-side and resources otherwise fan only
/// on a change, so an idle full-HP member showed blank bars). The one home for
/// "the group changed, tell the group": membership changes, a member leaving
/// the world, and a member's level moving. Sends nothing for a group that no
/// longer exists.
pub fn fan_current_roster(
    server: &mut RenetServer,
    connections: &HashMap<ClientId, PerConnection>,
    group_manager: &GroupManager,
    gid: GroupId,
) {
    let Some(g) = group_manager.groups.get(&gid) else {
        return;
    };
    send_roster(server, connections, g, &g.members);
    for m in &g.members {
        if let Some(c) = connections.get(m) {
            fan_out_resources(server, &g.members, c);
        }
    }
}

/// Sends `group`'s roster as it stands to `recipients`, who are in it. Not one
/// of a single name: whoever has invited somebody, and not been answered, is on
/// the books as a group of one, and is in no group as far as they know.
pub fn send_roster(
    server: &mut RenetServer,
    connections: &HashMap<ClientId, PerConnection>,
    group: &Group,
    recipients: &[ClientId],
) {
    if group.members.len() < 2 {
        return;
    }
    let rows = group_member_rows(connections, &group.members);
    let mode = group.loot_mode.to_u8();
    fan_group_roster(server, recipients, group.id, group.leader, rows, mode);
}

/// Tell each of `members` that group `gid` is over for them: an empty roster,
/// which the client reads as "clear the group" (the leaver, a kicked member,
/// and the last one left when a group dissolves).
pub fn fan_group_ended(server: &mut RenetServer, members: &[ClientId], gid: GroupId) {
    for &m in members {
        fan_group_roster(server, std::slice::from_ref(&m), gid, m, Vec::new(), 0);
    }
}

/// Private XP grant to the kill-credit recipient. Mirrors
/// `send_loot_granted`'s single-recipient shape on the reliable system
/// channel. `current` / `to_next` carry the player's authoritative xp into the
/// current level + that level's band, populated by `world::progression` now
/// that the server owns xp/leveling. The client mirrors them onto its bar.
pub fn send_xp_gained(
    server: &mut RenetServer,
    recipient_id: ClientId,
    amount: i32,
    current: i32,
    to_next: i32,
) {
    let msg = ServerWorldMsg::XpGained {
        amount,
        current,
        to_next,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0024 — private quest-journal seed on EnterWorld: every active quest
/// with its per-objective progress, plus the character's full completed set
/// (so the client can grey out re-offers instead of letting a player redo a
/// quest for zero XP). This is what makes the journal survive relog/restart.
pub fn send_quest_snapshot(
    server: &mut RenetServer,
    recipient_id: ClientId,
    active: Vec<(String, Vec<i32>)>,
    completed: Vec<String>,
) {
    let msg = ServerWorldMsg::QuestSnapshot { active, completed };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0024 — one objective counter moved, private to the quest holder (each
/// group member tracks their own counts). `count` is absolute, not a delta.
/// Replaced `KillCredit` as the online journal driver (the server counts
/// kills now — deliberately single-recipient, never the `EntityDied`
/// broadcast, so a bystander who only witnessed the death gets no credit).
pub fn send_quest_progress(
    server: &mut RenetServer,
    recipient_id: ClientId,
    quest_id: &str,
    objective_index: u32,
    count: i32,
) {
    let msg = ServerWorldMsg::QuestProgress {
        quest_id: quest_id.to_string(),
        objective_index,
        count,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0024 — a turn-in succeeded and paid out. Private to the turn-in-er;
/// the client flips its journal entry to COMPLETED off this (never
/// optimistically — the server may have rejected instead).
pub fn send_quest_completed(server: &mut RenetServer, recipient_id: ClientId, quest_id: &str) {
    let msg = ServerWorldMsg::QuestCompleted {
        quest_id: quest_id.to_string(),
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0024 — a quest accept / abandon / turn-in was refused; the client
/// prints `reason` to the combat log (a redo attempt now gets a visible line
/// instead of silently paying nothing). `rollback = true` ONLY for accept-phase
/// refusals, telling the client to undo its optimistic journal add; a turn-in
/// refusal passes `false` so the client keeps the still-tracked entry.
pub fn send_quest_rejected(
    server: &mut RenetServer,
    recipient_id: ClientId,
    quest_id: &str,
    reason: &str,
    rollback: bool,
) {
    let msg = ServerWorldMsg::QuestRejected {
        quest_id: quest_id.to_string(),
        reason: reason.to_string(),
        rollback,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// Private `LevelUp` to one player: the authoritative new level + xp totals.
/// The client mirrors the level number and applies the matching intrinsic
/// stat deltas locally (the two level tables are kept in lockstep); the new
/// max pools arrive alongside via the resource fan. Used for both level-ups
/// and de-levels (a death penalty can lower `new_level`).
pub fn send_level_up(
    server: &mut RenetServer,
    recipient_id: ClientId,
    new_level: u32,
    xp: i32,
    xp_to_next: i32,
) {
    let msg = ServerWorldMsg::LevelUp {
        new_level,
        xp,
        xp_to_next,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes);
    }
}

/// Fan out a `LootBagSpawn` for `bag` to every recipient. Used for the
/// initial spawn fan-out on enemy death and (sub-task 4B) re-snapshots
/// when items are removed. Bag despawn rides the generic
/// `EntityDespawn` since the id partition lets the client route by id.
pub fn fan_out_loot_bag_spawn(server: &mut RenetServer, recipients: &[ClientId], bag: &LootBag) {
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::LootBagSpawn {
        bag_id: bag.id,
        pos: Vec3 {
            x: bag.pos.x,
            y: bag.pos.y,
            z: bag.pos.z,
        },
        items: bag.snapshot(),
        coins: bag.coins,
        creature_name: bag.creature_name.clone(),
    };
    let Some(bytes) = encode(&msg) else {
        return;
    };
    for &recipient_id in recipients {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes.clone());
    }
}

/// Fan out a `CorpseSpawn` for `corpse` to `recipients` (corpse / resurrection
/// Slice 1). Encoded once, cloned per recipient — mirrors
/// `fan_out_loot_bag_spawn`. Used on death and when a corpse first becomes
/// visible to a player (AOI entry / boot-loaded).
pub fn fan_out_corpse_spawn(
    server: &mut RenetServer,
    recipients: &[ClientId],
    corpse: &super::corpses::Corpse,
) {
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::CorpseSpawn {
        corpse_id: corpse.id,
        owner_id: corpse.owner_char as u64,
        owner_name: corpse.owner_name.clone(),
        pos: Vec3 {
            x: corpse.pos.x,
            y: corpse.pos.y,
            z: corpse.pos.z,
        },
    };
    let Some(bytes) = encode(&msg) else {
        return;
    };
    for &recipient_id in recipients {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes.clone());
    }
}

/// Send a corpse's contents PRIVATELY to one recipient (the owner) — corpse /
/// resurrection Slice 2. Drives the owner's loot window; snapshot-style, re-sent
/// in full after each partial loot. Peers never get this (the gear list is
/// owner-only), so it is a single-recipient send, NOT a fan.
pub fn send_corpse_contents(
    server: &mut RenetServer,
    recipient: ClientId,
    corpse: &super::corpses::Corpse,
) {
    let items: Vec<(String, u32)> = corpse
        .items
        .iter()
        .map(|s| (s.item_path.clone(), s.count))
        .collect();
    let msg = ServerWorldMsg::CorpseContents {
        corpse_id: corpse.id,
        items,
        coins: corpse.coins,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

/// Offer a resurrection to a corpse's owner PRIVATELY — corpse / resurrection
/// Slice 3. The owner's client shows an accept/decline prompt; `xp_percent` is for
/// the prompt text only (the server computes the real refund on accept).
pub fn send_resurrect_offer(
    server: &mut RenetServer,
    recipient: ClientId,
    offer: &super::connection::ResOffer,
) {
    let msg = ServerWorldMsg::ResurrectOffer {
        corpse_id: offer.corpse_id,
        caster_name: offer.caster_name.clone(),
        xp_percent: offer.xp_percent,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

/// Snap one client's local player to `pos` — corpse / resurrection Slice 3 summons
/// the living player to their corpse on accept. Server-authoritative reposition.
pub fn send_teleport(server: &mut RenetServer, recipient: ClientId, pos: super::connection::Vec3f) {
    let msg = ServerWorldMsg::Teleport {
        pos: Vec3 {
            x: pos.x,
            y: pos.y,
            z: pos.z,
        },
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

/// Fan out a HealthUpdate for any entity id (player char_id or enemy
/// id). Encoded once and cloned per recipient.
pub fn fan_out_health_update(
    server: &mut RenetServer,
    recipients: &[ClientId],
    id: protocol::world::EntityId,
    hp: f32,
    max_hp: f32,
) {
    let msg = ServerWorldMsg::HealthUpdate { id, hp, max_hp };
    show(server, recipients, &msg, &[id]);
}

/// Track 6 sub-task 3b — fan out a ManaUpdate. Used by the CastSpell
/// handler after it deducts the spell's mana cost from the caster.
pub fn fan_out_mana_update(
    server: &mut RenetServer,
    recipients: &[ClientId],
    id: protocol::world::EntityId,
    mp: f32,
    max_mp: f32,
) {
    let msg = ServerWorldMsg::ManaUpdate { id, mp, max_mp };
    show(server, recipients, &msg, &[id]);
}

/// Build a Position message for `entity`. Returns encoded bytes for
/// the caller to clone-and-send per recipient — same pattern as
/// `build_position_msg` for players.
pub fn build_enemy_position_msg(entity: &Entity) -> Option<Vec<u8>> {
    let msg = ServerWorldMsg::Position {
        id: entity.id,
        pos: Vec3 {
            x: entity.pos.x,
            y: entity.pos.y,
            z: entity.pos.z,
        },
        vel: Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        yaw: entity.yaw,
        sequence: entity.seq,
    };
    encode(&msg)
}

/// Fan out an `EntityTarget` to every recipient. Used on enemy aggro-
/// target switch. Encoded once, cloned per recipient.
pub fn fan_out_entity_target(
    server: &mut RenetServer,
    recipients: &[ClientId],
    id: protocol::world::EntityId,
    target: Option<protocol::world::EntityId>,
) {
    let msg = ServerWorldMsg::EntityTarget { id, target };
    show(server, recipients, &msg, &[id]);
}

/// Tell one client, in plain words, why the server refused something.
///
/// Server-authoritative actions that fail used to log the reason and return,
/// sending the client nothing at all. The client then either kept a stale view
/// (the 2026-08-18 inventory desync, which lasted until relog) or announced a
/// success that never happened (a vendor purchase saying "Ordered" while the
/// server refused for a full inventory, so the item looked like it vanished).
/// Authority only helps if disagreement is reported.
///
/// Uses the System chat channel, which already exists, is already decoded, and
/// already renders as an unattributed line — so reporting a refusal costs no
/// protocol bump, no gdext rebuild and no client re-export.
pub fn send_refusal(server: &mut RenetServer, recipient: ClientId, text: &str) {
    fan_out_chat_message(
        server,
        &[recipient],
        "",
        protocol::world::ChatChannel::System,
        text,
    );
}

/// PD_W0027 — a positive one-liner on the System channel. Same transport as
/// `send_refusal`; the separate name keeps success paths reading honestly.
pub fn send_system_line(server: &mut RenetServer, recipient: ClientId, text: &str) {
    send_refusal(server, recipient, text);
}

/// Refuse a `UseSkill` privately (client-authority audit item 6): the reason
/// for the chat line and the skill's name, so the client drops the cooldown
/// it started. The server stamped nothing and charged nothing.
pub fn send_skill_fail(
    server: &mut RenetServer,
    recipient: ClientId,
    skill_name: &str,
    reason: &str,
) {
    let msg = ServerWorldMsg::SkillFail {
        skill_name: skill_name.to_string(),
        reason: reason.to_string(),
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

/// One faction standing to its owner (factions, 2026-10-23): the number the
/// faction's NPCs see and its con level.
pub fn send_faction_update(
    server: &mut RenetServer,
    recipient: ClientId,
    faction: &super::factions::Faction,
    shown: f32,
) {
    let msg = ServerWorldMsg::FactionUpdate {
        faction_id: faction.id.clone(),
        name: faction.name.clone(),
        standing: shown,
        level: super::factions::level_for(shown).as_wire(),
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

/// Apply faction hits to a character (a kill's derived hits or a quest's
/// explicit ones): each clamps, flips the dirty flag, is told with EQ's line
/// and fanned as a `FactionUpdate`. A zero hit is skipped.
pub fn apply_faction_hits(
    server: &mut RenetServer,
    recipient: ClientId,
    conn: &mut PerConnection,
    hits: &[(String, f32)],
) {
    for (faction_id, delta) in hits {
        if *delta == 0.0 || !delta.is_finite() {
            continue;
        }
        let Some(faction) = super::factions::lookup(faction_id) else {
            continue;
        };
        let entry = conn.factions.entry(faction.id.clone()).or_insert(0.0);
        let applied = super::factions::apply_hit(entry, *delta);
        let personal = *entry;
        conn.factions_dirty = true;
        let shown = conn.faction_shown(faction);
        send_system_line(
            server,
            recipient,
            &super::factions::change_line(faction, applied, personal),
        );
        send_faction_update(server, recipient, faction, shown);
        tracing::info!(
            char_id = conn.char_id,
            faction = %faction.id,
            delta,
            applied,
            standing = shown,
            level = super::factions::level_for(shown).name(),
            "faction standing changed"
        );
    }
}

/// Every standing the character has moved, on entering the world, so the
/// client follows the server's numbers from the first frame.
pub fn send_factions_snapshot(server: &mut RenetServer, recipient: ClientId, conn: &PerConnection) {
    let mut ids: Vec<&String> = conn.factions.keys().collect();
    ids.sort();
    for id in ids {
        if let Some(faction) = super::factions::lookup(id) {
            let shown = conn.faction_shown(faction);
            send_faction_update(server, recipient, faction, shown);
        }
    }
}

/// Tell the owner their alignment when it is due: always when `force` (the
/// enter-world send), otherwise once it has moved a hundredth of a point or
/// crossed a tier since the last send (a spell's delta alone never fans one).
pub fn send_alignment_if_due(
    server: &mut RenetServer,
    recipient: ClientId,
    conn: &mut PerConnection,
    force: bool,
) {
    let due = match conn.alignment_sent {
        None => true,
        Some(sent) => {
            force
                || (conn.alignment - sent).abs() >= 0.01
                || super::alignment::tier_for(sent) != super::alignment::tier_for(conn.alignment)
        }
    };
    if !due {
        return;
    }
    conn.alignment_sent = Some(conn.alignment);
    let msg = ServerWorldMsg::AlignmentUpdate {
        score: conn.alignment,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

/// Move a character's alignment by `delta` through the momentum rule and
/// tell them if it is due. A tier change is logged (it is what swaps a
/// Paladin's or Shadow Knight's kit).
pub fn move_alignment(
    server: &mut RenetServer,
    recipient: ClientId,
    conn: &mut PerConnection,
    delta: f32,
) {
    if delta == 0.0 || !delta.is_finite() {
        return;
    }
    let before = conn.alignment;
    conn.alignment = super::alignment::apply(before, delta);
    let tier_before = super::alignment::tier_for(before);
    let tier_now = super::alignment::tier_for(conn.alignment);
    if tier_before != tier_now {
        tracing::info!(
            char_id = conn.char_id,
            from = tier_before.name(),
            to = tier_now.name(),
            score = conn.alignment,
            "alignment tier changed"
        );
    }
    send_alignment_if_due(server, recipient, conn, false);
}

/// Sends a line of chat to those of `recipients` who have room for talk
/// (`TALK_ROOM`), and a line of the server's own (the System channel) to all of
/// them. Whether everybody was sent it.
pub fn fan_out_chat_message(
    server: &mut RenetServer,
    recipients: &[ClientId],
    speaker: &str,
    channel: protocol::world::ChatChannel,
    text: &str,
) -> bool {
    let msg = ServerWorldMsg::ChatMessage {
        speaker: speaker.to_string(),
        channel,
        text: text.to_string(),
        // Language gating isn't wired up server-side yet; empty string
        // tells the client "no specific language", which falls back to
        // the receiver's native rendering.
        lang: String::new(),
    };
    let kept_free = if channel == protocol::world::ChatChannel::System {
        0
    } else {
        TALK_ROOM
    };
    send_with_room(server, recipients, &msg, &[], kept_free)
}

/// What the room sees somebody do, in words (the eating emote): a System line,
/// which the client prints without a speaker, but talk like any other to those
/// who hear it.
pub fn fan_out_emote(server: &mut RenetServer, recipients: &[ClientId], text: &str) {
    let msg = ServerWorldMsg::ChatMessage {
        speaker: String::new(),
        channel: protocol::world::ChatChannel::System,
        text: text.to_string(),
        lang: String::new(),
    };
    send_with_room(server, recipients, &msg, &[], TALK_ROOM);
}

pub fn send_inspect_result(
    server: &mut RenetServer,
    recipient: ClientId,
    target_char_id: i64,
    target_name: String,
    slots: Vec<(u8, String)>,
) {
    let msg = ServerWorldMsg::InspectResult {
        target_char_id,
        target_name,
        slots,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

/// Fan out `EnemySpawn` for `entity` to every recipient. Encoded once and
/// cloned per recipient. Used for live spawns (new mob appears → broadcast
/// to all in_world clients) and late-joiner seed (new client enters world
/// → server sends every living enemy). `replaces` names the id this mob
/// takes over (a charm ending), `None` otherwise.
pub fn fan_out_enemy_spawn(
    server: &mut RenetServer,
    recipients: &[ClientId],
    entity: &Entity,
    replaces: Option<protocol::world::EntityId>,
) {
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::EnemySpawn {
        id: entity.id,
        mob_name: entity.mob.name.clone(),
        level: entity.mob.level,
        max_hp: entity.max_hp,
        hp: entity.hp,
        pos: Vec3 {
            x: entity.pos.x,
            y: entity.pos.y,
            z: entity.pos.z,
        },
        yaw: entity.yaw,
        replaces,
    };
    let Some(bytes) = encode(&msg) else {
        return;
    };
    for &recipient_id in recipients {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes.clone());
    }
    fan_out_what_is_on_it(server, recipients, entity);
}

/// The word that goes with a creature's spawn when there is anything on it. It
/// is told of again only when that changes (`Entity::status_moved`): whoever
/// came upon a pet with ten minutes of haste on it, or a creature somebody else
/// had rooted, saw nothing there, and woke what was asleep.
fn fan_out_what_is_on_it(server: &mut RenetServer, recipients: &[ClientId], entity: &Entity) {
    if !entity.status_pairs().is_empty() {
        fan_out_pet_buff_snapshot(server, recipients, entity);
    }
}

/// Track 13 — fan a BuffSnapshot for a pet's or a mob's status under its
/// id, so the owner + bystanders render its buff bar (the client routes
/// the snapshot by id partition). Mirror of `fan_out_buff_snapshot`.
/// Since spell batch step 5 the payload is `Entity::status_pairs`: buffs,
/// DoTs and crowd control, so a mob's target frame shows what is on it.
/// Shown like anything else (`show`), to a pet's owner whatever room there is.
pub fn fan_out_pet_buff_snapshot(
    server: &mut RenetServer,
    recipients: &[ClientId],
    entity: &Entity,
) {
    let msg = ServerWorldMsg::BuffSnapshot {
        target: entity.id,
        buffs: entity.status_pairs(),
    };
    show(server, recipients, &msg, entity.owner.as_slice());
}

/// Track 13.2 — fan out a full `InventorySnapshot` privately to one
/// recipient (the owning client). Used to seed the client with its
/// persisted inventory on EnterWorld so the local UI renders from
/// authoritative state rather than the legacy local Inventory
/// autoload.
pub fn send_inventory_snapshot(
    server: &mut RenetServer,
    recipient: ClientId,
    entries: Vec<(String, u32, String, u32)>,
) {
    let msg = ServerWorldMsg::InventorySnapshot { entries };
    let Some(bytes) = encode(&msg) else { return };
    server.send_message(recipient, CHANNEL_SYSTEM, bytes);
}

/// Track 13.2 — fan an `InventoryDelta` privately to one recipient
/// when a single slot mutates (loot grant, MoveItem source / dest,
/// drop, equip). `item_path = None` clears the slot.
pub fn send_inventory_delta(
    server: &mut RenetServer,
    recipient: ClientId,
    location: String,
    slot: u32,
    item_path: Option<String>,
    count: u32,
) {
    let msg = ServerWorldMsg::InventoryDelta {
        location,
        slot,
        item_path,
        count,
    };
    let Some(bytes) = encode(&msg) else { return };
    server.send_message(recipient, CHANNEL_SYSTEM, bytes);
}

/// Send one slot's current contents as an `InventoryDelta`. `contents` is what
/// `Inventory::peek_at` returned for the slot; `None` means it is now empty.
pub fn send_slot_delta(
    server: &mut RenetServer,
    recipient: ClientId,
    location: String,
    slot: u32,
    contents: Option<(String, u32)>,
) {
    let (item_path, count) = match contents {
        Some((path, count)) => (Some(path), count),
        None => (None, 0),
    };
    send_inventory_delta(server, recipient, location, slot, item_path, count);
}

/// Track 11 — fan out `PetSpawn` for a freshly summoned pet. Same
/// pattern as `fan_out_enemy_spawn`; the variant carries the owner's
/// char_id so the client can route the pet under the right player.
/// Caller is responsible for `entity.owner.is_some()`. `replaces` names the
/// enemy id a charm just converted, `None` for a summon.
pub fn fan_out_pet_spawn(
    server: &mut RenetServer,
    recipients: &[ClientId],
    entity: &Entity,
    replaces: Option<protocol::world::EntityId>,
) {
    if recipients.is_empty() {
        return;
    }
    let owner = match entity.owner {
        Some(o) => o,
        None => return,
    };
    let msg = ServerWorldMsg::PetSpawn {
        id: entity.id,
        owner,
        pet_name: entity.mob.name.clone(),
        level: entity.mob.level,
        max_hp: entity.max_hp,
        hp: entity.hp,
        pos: Vec3 {
            x: entity.pos.x,
            y: entity.pos.y,
            z: entity.pos.z,
        },
        yaw: entity.yaw,
        replaces,
    };
    let Some(bytes) = encode(&msg) else {
        return;
    };
    for &recipient_id in recipients {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes.clone());
    }
    fan_out_what_is_on_it(server, recipients, entity);
}

/// The spawn message for anything in the `enemies` map: `PetSpawn` for a
/// pet, `EnemySpawn` otherwise. Dispatching on the entity rather than on its
/// id partition is the point: the partitions stack (player < enemy < bag <
/// pet) and a partition test in the wrong order once swallowed pets into a
/// bag arm, so a player walking into view of an existing pet never saw it.
pub fn fan_out_entity_spawn(server: &mut RenetServer, recipients: &[ClientId], entity: &Entity) {
    if entity.is_pet() {
        fan_out_pet_spawn(server, recipients, entity, None);
    } else {
        fan_out_enemy_spawn(server, recipients, entity, None);
    }
}

/// Fan out a CastStart for `caster` to every recipient. Encoded once and
/// cloned per recipient. Used both for live broadcast (sender → other
/// in_world peers) and late-joiner seed (server → newcomer with remaining
/// duration).
pub fn fan_out_cast_start(
    server: &mut RenetServer,
    recipients: &[ClientId],
    caster: u64,
    spell_name: String,
    duration: f32,
) {
    let msg = ServerWorldMsg::CastStart {
        caster,
        spell_name,
        duration,
    };
    show(server, recipients, &msg, &[]);
}

/// A jump's one-shot to the players who can see the jumper (the jumper is
/// not among `recipients`; their own client already played the hop).
pub fn fan_out_player_jumped(server: &mut RenetServer, recipients: &[ClientId], id: u64) {
    let msg = ServerWorldMsg::PlayerJumped { id };
    show(server, recipients, &msg, &[]);
}

pub fn fan_out_cast_complete(
    server: &mut RenetServer,
    recipients: &[ClientId],
    caster: u64,
    spell_name: String,
) {
    let msg = ServerWorldMsg::CastComplete { caster, spell_name };
    show(server, recipients, &msg, &[]);
}

pub fn fan_out_cast_fail(
    server: &mut RenetServer,
    recipients: &[ClientId],
    caster: u64,
    reason: String,
) {
    let msg = ServerWorldMsg::CastFail { caster, reason };
    show(server, recipients, &msg, &[caster]);
}

/// Fan out a combat hit. The attacker's `caster` id, the target's id,
/// and the damage payload travel verbatim. Encoded once, cloned per
/// recipient — same pattern as the other fan-outs.
///
/// A blow, like a miss and all else below, is about both of the two, and either
/// is told whatever room there is: one that lands stands a seated player up, and
/// their own client has only this to know it by.
pub fn fan_out_hit(
    server: &mut RenetServer,
    recipients: &[ClientId],
    attacker: u64,
    target: u64,
    amount: i32,
    crit: bool,
    dmg_type: protocol::world::DamageType,
) {
    let msg = ServerWorldMsg::Hit {
        attacker,
        target,
        amount,
        crit,
        dmg_type,
    };
    show(server, recipients, &msg, &[attacker, target]);
}

/// PD_W0025 — announce a server-authoritative weapon proc so the client renders
/// the named proc hit ("<proc_name> for <amount>", elemental flash by dmg_type).
/// The damage itself was already applied to the target on the server (folded into
/// the swing); this is display-only, like `fan_out_hit`.
#[allow(clippy::too_many_arguments)]
pub fn fan_out_proc_triggered(
    server: &mut RenetServer,
    recipients: &[ClientId],
    attacker: u64,
    target: u64,
    proc_name: String,
    amount: i32,
    crit: bool,
    dmg_type: protocol::world::DamageType,
) {
    let msg = ServerWorldMsg::ProcTriggered {
        attacker,
        target,
        proc_name,
        amount,
        crit,
        dmg_type,
    };
    show(server, recipients, &msg, &[attacker, target]);
}

/// Track 6 — broadcast a DamageShieldTrigger so both attacker + defender
/// clients can log the reflect and render floating damage on the attacker.
pub fn fan_out_damage_shield_trigger(
    server: &mut RenetServer,
    recipients: &[ClientId],
    defender: u64,
    attacker: u64,
    amount: i32,
    shield_name: String,
) {
    let msg = ServerWorldMsg::DamageShieldTrigger {
        defender,
        attacker,
        amount,
        shield_name,
    };
    show(server, recipients, &msg, &[attacker, defender]);
}

pub fn fan_out_miss(server: &mut RenetServer, recipients: &[ClientId], attacker: u64, target: u64) {
    let msg = ServerWorldMsg::Miss { attacker, target };
    show(server, recipients, &msg, &[attacker, target]);
}

pub fn fan_out_evade(
    server: &mut RenetServer,
    recipients: &[ClientId],
    attacker: u64,
    target: u64,
) {
    let msg = ServerWorldMsg::Evade { attacker, target };
    show(server, recipients, &msg, &[attacker, target]);
}

pub fn fan_out_entity_died(server: &mut RenetServer, recipients: &[ClientId], entity_id: u64) {
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::EntityDied { id: entity_id };
    let Some(bytes) = encode(&msg) else { return };
    for recipient in recipients {
        server.send_message(*recipient, CHANNEL_SYSTEM, bytes.clone());
    }
}

/// Fan out the buff snapshot for `conn` to every recipient. Track 6
/// sub-task 4a: derived from server-authoritative `active_buffs`
/// instead of the deprecated client-broadcast cache. Sends an empty
/// snapshot (representing "no buffs") if active_buffs is empty —
/// new joiners need to know peer state regardless.
pub fn fan_out_buff_snapshot(
    server: &mut RenetServer,
    recipients: &[ClientId],
    conn: &PerConnection,
) {
    let payload = super::buffs::snapshot_pairs(&conn.active_buffs);
    let msg = ServerWorldMsg::BuffSnapshot {
        target: conn.char_id as u64,
        buffs: payload,
    };
    show(server, recipients, &msg, &[conn.char_id as ClientId]);
}

// ── PD_W0028 — trade window fans, all private per-party. ──
pub fn send_trade_opened(
    server: &mut RenetServer,
    recipient: ClientId,
    partner_id: u64,
    partner_name: String,
) {
    let msg = ServerWorldMsg::TradeOpened {
        partner_id,
        partner_name,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

pub fn send_trade_offer_update(
    server: &mut RenetServer,
    recipient: ClientId,
    mine: bool,
    slots: Vec<(String, u32)>,
    coins: Coins,
) {
    let msg = ServerWorldMsg::TradeOfferUpdate { mine, slots, coins };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

pub fn send_trade_accept_state(
    server: &mut RenetServer,
    recipient: ClientId,
    you: bool,
    them: bool,
) {
    let msg = ServerWorldMsg::TradeAcceptState { you, them };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

pub fn send_trade_closed(
    server: &mut RenetServer,
    recipient: ClientId,
    committed: bool,
    reason: &str,
) {
    let msg = ServerWorldMsg::TradeClosed {
        committed,
        reason: reason.to_string(),
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(recipient, CHANNEL_SYSTEM, bytes);
    }
}

/// The world clock's hour (`clock::current_hour`), to one player entering
/// the world or to everyone on the slow cadence. Clients keep their own
/// time between sends; this only keeps them in step with each other.
pub fn fan_out_time_of_day(server: &mut RenetServer, recipients: &[ClientId], hour: f32) {
    if recipients.is_empty() {
        return;
    }
    let msg = ServerWorldMsg::TimeOfDay { hour };
    let Some(bytes) = encode(&msg) else {
        return;
    };
    for &recipient_id in recipients {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes.clone());
    }
}

/// Track 14 follow-up — fan a `CoinsUpdate` privately to one
/// client. Vendor BuyItem / SellItem use this after mutating
/// `conn.coins`. Carries the full four-tier `Coins` wallet
/// (`ServerWorldMsg::CoinsUpdate`); gdext-net re-emits it as four ints.
/// The hunger window's feed, to its owner only (`hunger::update_due` says
/// when). Never fanned: another player's appetite is nobody else's business.
pub fn send_hunger_update(server: &mut RenetServer, client_id: ClientId, conn: &PerConnection) {
    let msg = ServerWorldMsg::HungerUpdate {
        hunger_secs: conn.hunger_secs,
        thirst_secs: conn.thirst_secs,
        cap_secs: super::hunger::FULLNESS_CAP_SECS,
        drain_per_sec: super::hunger::drain_rate_now(conn),
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// The air a body has left, to its owner only (`tick/breath.rs` says when).
pub fn send_breath_update(
    server: &mut RenetServer,
    client_id: ClientId,
    air_secs: f32,
    full_secs: f32,
) {
    let msg = ServerWorldMsg::BreathUpdate {
        air_secs,
        full_secs,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// A door opened or shut (world/doors.rs), to everyone in the world: a
/// client's own body is stopped by a door it believes shut.
pub fn fan_out_door_state(
    server: &mut RenetServer,
    recipients: &[ClientId],
    door: u16,
    open: bool,
) {
    let Some(bytes) = encode(&ServerWorldMsg::DoorState { door, open }) else {
        return;
    };
    for &recipient_id in recipients {
        server.send_message(recipient_id, CHANNEL_SYSTEM, bytes.clone());
    }
}

/// Every door standing open, to one player entering the world.
pub fn send_door_states(server: &mut RenetServer, client_id: ClientId, open: Vec<u16>) {
    if let Some(bytes) = encode(&ServerWorldMsg::DoorStates { open }) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

pub fn send_coins_update(server: &mut RenetServer, client_id: ClientId, coins: Coins) {
    let msg = ServerWorldMsg::CoinsUpdate { coins };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0015 — fan a `BankSnapshot` (the player's bank balance) privately to
/// one client, after deposit/withdraw and on bank-open. Mirrors
/// `send_coins_update`; gdext-net re-emits it as four ints.
pub fn send_bank_snapshot(server: &mut RenetServer, client_id: ClientId, bank: Coins) {
    let msg = ServerWorldMsg::BankSnapshot { coins: bank };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0016 — fan one item vault's full contents privately to one client,
/// after each store/withdraw and on enter-world. `shared` picks which vault.
pub fn send_bank_item_snapshot(
    server: &mut RenetServer,
    client_id: ClientId,
    shared: bool,
    snapshot: super::inventory::VaultSnapshot,
) {
    let msg = ServerWorldMsg::BankItemSnapshot {
        shared,
        entries: snapshot.entries,
        bag_entries: snapshot.bag_entries,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// PD_W0015 — privately tell one client a bank action was refused; the
/// client logs `reason`. Mirrors `send_loot_rejected`.
pub fn send_bank_rejected(server: &mut RenetServer, client_id: ClientId, reason: String) {
    let msg = ServerWorldMsg::BankRejected { reason };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// Track 18.1 — fan a per-skill advance event privately to the
/// owning client. Called from the attack / cast / armor-hit paths
/// when `skills::try_advance` returns Some.
/// The server-held spell bar, to its owner only.
pub fn send_spell_gems(server: &mut RenetServer, client_id: ClientId, conn: &PerConnection) {
    let msg = ServerWorldMsg::SpellGems {
        gems: super::spell_gems::snapshot(&conn.spell_gems),
        seeded: conn.spell_gems_seeded,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// The outcome that has the tick loop write the bar as it now stands.
fn spell_gems_changed(conn: &PerConnection) -> Outcome {
    Outcome::SpellGemsChanged {
        char_id: conn.char_id,
        gems: conn
            .spell_gems
            .iter()
            .map(|(g, s)| (*g, s.clone()))
            .collect(),
        seeded: conn.spell_gems_seeded,
    }
}

pub fn send_skill_progress_update(
    server: &mut RenetServer,
    client_id: ClientId,
    kind: protocol::world::SkillKind,
    key: String,
    new_score: i32,
) {
    let msg = ServerWorldMsg::SkillProgressUpdate {
        kind,
        key,
        new_score: new_score.max(0) as u32,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// Track 18.1 — seed the connecting client with all three skill
/// score maps. Sent on enter-world right after the inventory + coin
/// seeds so the GDScript autoloads have authoritative starting state
/// before any try_advance roll fires.
pub fn send_skill_progress_snapshot(
    server: &mut RenetServer,
    client_id: ClientId,
    conn: &PerConnection,
) {
    let (weapon, armor, casting, utility) = super::skills::snapshot(conn);
    let msg = ServerWorldMsg::SkillProgressSnapshot {
        weapon,
        armor,
        casting,
        utility,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// Fan out the connection's current resources as three separate
/// ServerWorldMsg variants. Track 6 made these server-authoritative —
/// the values come straight from `conn.hp` / `conn.mp` / `conn.stamina`
/// (the DB-loaded snapshot at spawn, mutated by regen + combat).
pub fn fan_out_resources(server: &mut RenetServer, recipients: &[ClientId], conn: &PerConnection) {
    let id = conn.char_id as u64;
    let updates = [
        ServerWorldMsg::HealthUpdate {
            id,
            hp: conn.hp,
            max_hp: conn.max_hp,
        },
        ServerWorldMsg::ManaUpdate {
            id,
            mp: conn.mp,
            max_mp: conn.max_mp,
        },
        ServerWorldMsg::StaminaUpdate {
            id,
            stamina: conn.stamina,
            max: conn.max_stamina,
        },
    ];
    for update in &updates {
        show(server, recipients, update, &[id]);
    }
}

fn send_connect_ok(server: &mut RenetServer, client_id: ClientId, conn: &PerConnection) {
    let msg = ServerWorldMsg::ConnectOk {
        player_id: conn.char_id as u64,
        name: conn.name.clone(),
        race: conn.race.clone(),
        class: conn.class.clone(),
        level: conn.level.max(0) as u32,
        is_gm: conn.is_gm,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

pub fn send_kick(server: &mut RenetServer, client_id: ClientId, code: KickCode, reason: &str) {
    send_kick_with_reconnect(server, client_id, code, reason, None);
}

/// Camp slice B — confirm a `/camp` countdown state to one client. `active =
/// true` with `remaining_secs = CAMP_SECS` starts the client display; `active =
/// false` (remaining 0) tells it to hide the countdown on a cancel. Completion
/// is NOT signalled this way — the server logs the player out, so the disconnect
/// is the success signal.
pub fn send_camp_update(
    server: &mut RenetServer,
    client_id: ClientId,
    remaining_secs: u32,
    active: bool,
) {
    let msg = ServerWorldMsg::CampUpdate {
        remaining_secs,
        active,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// Same as [`send_kick`] but populates `reconnect_after_secs` so the client
/// can show a "retry in N seconds" countdown. Used by the deny-login path
/// when the refused account is lingering linkdead: the remaining linkdead
/// seconds are the soonest a fresh relogin can succeed.
pub fn send_kick_with_reconnect(
    server: &mut RenetServer,
    client_id: ClientId,
    code: KickCode,
    reason: &str,
    reconnect_after_secs: Option<u32>,
) {
    let msg = ServerWorldMsg::Kick {
        reason: reason.to_string(),
        code,
        reconnect_after_secs,
    };
    if let Some(bytes) = encode(&msg) {
        server.send_message(client_id, CHANNEL_SYSTEM, bytes);
    }
}

/// How much of a player's channel has to be free for what they are only to
/// see: half of it. What a player has not yet said has arrived counts against
/// the channel, and past its limit the network library cuts them off, so what
/// others do may never fill it. The other half is kept for what a player has
/// to be told to be right about the world, and none of that is sent once for
/// every message somebody else sends.
///
/// Somebody who had less than this may have missed something that is told
/// once, when it changes: a health bar, a target, a bag. They are told what
/// is in view again when there is room (`tick/fanout.rs::show_again`).
pub const SHOW_ROOM: usize = 32 * 1024;

/// How much has to be free for what others say: three quarters. Talk fills a
/// quarter of a channel and no more, so that two people shouting never take
/// the room that health bars and loot are shown in.
pub const TALK_ROOM: usize = 48 * 1024;

/// How much has to be free for what is told a group once: a quarter.
const NOTICE_ROOM: usize = 16 * 1024;

/// Whether what `client` has yet to acknowledge leaves `kept_free` bytes of its
/// channel over.
pub fn room_for(server: &RenetServer, client: ClientId, kept_free: usize) -> bool {
    server.channel_available_memory(client, CHANNEL_SYSTEM) >= kept_free
}

/// Sends `msg` to those of `recipients` who have room to be shown it
/// (`SHOW_ROOM`), and to `whose` whether there is room or not: what is about a
/// player's own character is theirs to know. (An id that is no player's is
/// nobody's.)
pub fn show(
    server: &mut RenetServer,
    recipients: &[ClientId],
    msg: &ServerWorldMsg,
    whose: &[ClientId],
) {
    send_with_room(server, recipients, msg, whose, SHOW_ROOM);
}

/// Sends `msg` to those of `recipients` whose channel has `kept_free` bytes
/// free, and to `whose` whatever it has. Whether that was all of them.
fn send_with_room(
    server: &mut RenetServer,
    recipients: &[ClientId],
    msg: &ServerWorldMsg,
    whose: &[ClientId],
    kept_free: usize,
) -> bool {
    if recipients.is_empty() {
        return true;
    }
    let Some(bytes) = encode(msg) else {
        return false;
    };
    let mut all = true;
    for &recipient in recipients {
        if whose.contains(&recipient) || room_for(server, recipient, kept_free) {
            server.send_message(recipient, CHANNEL_SYSTEM, bytes.clone());
        } else {
            all = false;
        }
    }
    all
}

pub(crate) fn encode(msg: &ServerWorldMsg) -> Option<Vec<u8>> {
    match bincode::serde::encode_to_vec(msg, bincode_cfg()) {
        Ok(b) => Some(b),
        Err(e) => {
            tracing::error!(error = %e, ?msg, "failed to bincode-encode ServerWorldMsg");
            None
        }
    }
}

/// The most a client message may decode into, in bytes. The largest honest
/// message (a 512-byte chat line, a full trade offer, a seeded spell bar) is a
/// small fraction of it. The cap is what stops a forged length prefix (a
/// string or list claiming billions of entries) from making the decoder
/// reserve memory the bytes never back.
const CLIENT_MSG_DECODE_LIMIT: usize = 16 * 1024;

/// Decode one client message from untrusted bytes, refusing anything over
/// `CLIENT_MSG_DECODE_LIMIT`. Bytes after the message are ignored, not
/// refused: the protocol's compatibility rule is that a field appended to the
/// end of a variant is safe, so a newer client must still be understood by an
/// older server. Never panics; property tests feed it random and mutated bytes.
/// `from` names the sender in the (throttled) warning a failure logs.
pub fn decode_client(bytes: &[u8], from: ClientId) -> Option<ClientWorldMsg> {
    let cfg = bincode_cfg().with_limit::<CLIENT_MSG_DECODE_LIMIT>();
    match bincode::serde::decode_from_slice::<ClientWorldMsg, _>(bytes, cfg) {
        Ok((msg, _)) if bytes.len() > ORDINARY_MESSAGE && !may_be_long(&msg) => {
            warn_decode_failure(from, &"longer than anything of its kind can be");
            None
        }
        Ok((msg, _)) => Some(msg),
        Err(e) => {
            warn_decode_failure(from, &e);
            None
        }
    }
}

/// The longest any message is, in bytes, but for the few kinds a player writes
/// or that carry a list (`may_be_long`). The names in the others (a spell, an
/// item's path, a slot's place) are the game's own and well under a hundred
/// letters, and a refusal may write one in the journal as it came.
const ORDINARY_MESSAGE: usize = 300;

/// The kinds of message that are longer than `ORDINARY_MESSAGE` when they are
/// honest: a line of chat, a GM's command, and the spell bar a character
/// brings to its first login.
fn may_be_long(msg: &ClientWorldMsg) -> bool {
    matches!(
        msg,
        ClientWorldMsg::Chat { .. }
            | ClientWorldMsg::GmCommand { .. }
            | ClientWorldMsg::SeedSpellGems { .. }
    )
}

/// A forged client can send garbage as fast as it likes, and decoding comes
/// before any intent budget, so a warning per bad message would let one
/// client flood the log. At most one line a second, naming the client whose
/// failure opened the window and carrying how many failures it stands for.
fn warn_decode_failure(client_id: ClientId, error: &dyn std::fmt::Display) {
    use std::sync::Mutex;
    static WINDOW: Mutex<Option<(std::time::Instant, u64)>> = Mutex::new(None);
    let Ok(mut window) = WINDOW.lock() else {
        return;
    };
    let now = std::time::Instant::now();
    match window.as_mut() {
        Some((since, count)) if now.duration_since(*since) < std::time::Duration::from_secs(1) => {
            *count += 1;
        }
        _ => {
            let suppressed = window.map(|(_, count)| count).unwrap_or(0);
            tracing::warn!(client_id, error = %error, suppressed_last_second = suppressed, "failed to bincode-decode ClientWorldMsg");
            *window = Some((now, 0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::connection_config;
    use protocol::world::{ChatChannel, ClientWorldMsg};

    fn encode(msg: &ClientWorldMsg) -> Vec<u8> {
        bincode::serde::encode_to_vec(msg, bincode::config::standard()).expect("encode")
    }

    fn say(text: String) -> ClientWorldMsg {
        ClientWorldMsg::Chat {
            channel: ChatChannel::Say,
            text,
            target_name: None,
        }
    }

    #[test]
    fn message_name_is_the_variant_alone() {
        assert_eq!(message_name(&say("a secret".into())), "Chat");
        assert_eq!(message_name(&ClientWorldMsg::Sit), "Sit");
        assert_eq!(
            message_name(&ClientWorldMsg::SetTarget { target_id: Some(7) }),
            "SetTarget"
        );
    }

    #[test]
    fn a_valid_message_decodes() {
        assert!(decode_client(&encode(&say("hello".into())), 0).is_some());
    }

    /// The append-only compatibility rule: a newer client's extra trailing
    /// field must not make an older server drop the whole message.
    #[test]
    fn trailing_bytes_are_ignored() {
        let mut bytes = encode(&say("hello".into()));
        bytes.extend_from_slice(&[1, 2, 3]);
        assert!(decode_client(&bytes, 0).is_some());
    }

    #[test]
    fn a_message_over_the_decode_limit_is_refused() {
        let bytes = encode(&say("a".repeat(CLIENT_MSG_DECODE_LIMIT + 1)));
        assert!(decode_client(&bytes, 0).is_none());
    }

    /// A name of any other kind is the game's own and short. What a refusal
    /// writes in the journal of it is no longer than that.
    #[test]
    fn only_what_a_player_writes_or_brings_is_long() {
        let name = "n".repeat(ORDINARY_MESSAGE);
        let too_long = [
            ClientWorldMsg::CastStartBroadcast {
                spell_name: name.clone(),
                duration: 1.0,
            },
            ClientWorldMsg::MoveItem {
                src_location: name.clone(),
                src_slot: 0,
                dst_location: "base".into(),
                dst_slot: 0,
            },
            ClientWorldMsg::AcceptQuest {
                quest_id: name.clone(),
                giver_id: 0,
            },
        ];
        for msg in too_long {
            assert!(decode_client(&encode(&msg), 0).is_none(), "{msg:?}");
        }
        // The longest line, four bytes a letter; a GM's; ten gems named.
        let may = [
            say("\u{1F600}".repeat(MAX_CHAT_CHARS)),
            ClientWorldMsg::GmCommand { line: name },
            ClientWorldMsg::SeedSpellGems {
                gems: vec!["g".repeat(60); 10],
            },
        ];
        for msg in may {
            assert!(decode_client(&encode(&msg), 0).is_some(), "{msg:?}");
        }
    }

    /// Whatever others do, what a player is only shown of it leaves half of
    /// their channel free, and the library, which cuts off a client whose
    /// channel is full, has no reason to. What is about the player's own
    /// character is told all the same.
    #[test]
    fn what_others_do_never_fills_a_players_channel() {
        const PLAYER: ClientId = 7;
        const OTHER: u64 = 8;
        let mut server = RenetServer::new(connection_config());
        server.add_connection(PLAYER);
        let free = |server: &RenetServer| server.channel_available_memory(PLAYER, CHANNEL_SYSTEM);
        let longest = "\u{1F600}".repeat(MAX_CHAT_CHARS);
        let to = &[PLAYER];
        type Tell<'a> = &'a dyn Fn(&mut RenetServer, u64);
        let ordinary = protocol::world::DamageType::Physical;
        let shown: [(&str, Tell); 13] = [
            ("a cast begun", &|s, id| {
                fan_out_cast_start(s, to, id, "Smite".into(), 1.0)
            }),
            ("a cast done", &|s, id| {
                fan_out_cast_complete(s, to, id, "Smite".into())
            }),
            ("a cast broken off", &|s, id| {
                fan_out_cast_fail(s, to, id, "cancelled".into())
            }),
            ("a hit", &|s, id| {
                fan_out_hit(s, to, id, OTHER + 1, 3, false, ordinary)
            }),
            ("a miss", &|s, id| fan_out_miss(s, to, id, OTHER + 1)),
            ("an evade", &|s, id| fan_out_evade(s, to, id, OTHER + 1)),
            ("a jump", &|s, id| fan_out_player_jumped(s, to, id)),
            ("health", &|s, id| {
                fan_out_health_update(s, to, id, 1.0, 2.0)
            }),
            ("mana", &|s, id| fan_out_mana_update(s, to, id, 1.0, 2.0)),
            ("a target", &|s, id| fan_out_entity_target(s, to, id, None)),
            ("a line of chat", &|s, _| {
                fan_out_chat_message(s, to, "Somebody", ChatChannel::Shout, &longest);
            }),
            ("an invitation", &|s, id| {
                send_group_invited(s, PLAYER, id, "Somebody".into());
            }),
            ("an emote", &|s, _| {
                fan_out_emote(s, to, "Somebody takes a bite.")
            }),
        ];
        for (what, tell) in shown {
            for _ in 0..10_000 {
                tell(&mut server, OTHER);
            }
            assert!(server.is_connected(PLAYER), "cut off by {what}");
            assert!(free(&server) >= SHOW_ROOM - 2_048, "{what}");
        }
        // Their own blows, health and mana, a refusal of theirs, a word from the
        // server.
        let mut before = free(&server);
        for (what, tell) in shown[3..6].iter().chain(&shown[7..9]) {
            tell(&mut server, PLAYER);
            assert!(free(&server) < before, "their own {what}");
            before = free(&server);
        }
        // And the blows they take, whoever deals them.
        let hit = |s: &mut RenetServer| fan_out_hit(s, to, OTHER, PLAYER, 3, false, ordinary);
        let shield = |s: &mut RenetServer| {
            fan_out_damage_shield_trigger(s, to, PLAYER, OTHER, 3, "Thorns".into())
        };
        let taken: [&dyn Fn(&mut RenetServer); 4] = [
            &hit,
            &|s| fan_out_miss(s, to, OTHER, PLAYER),
            &|s| fan_out_evade(s, to, OTHER, PLAYER),
            &shield,
        ];
        for (n, tell) in taken.iter().enumerate() {
            tell(&mut server);
            assert!(free(&server) < before, "blow {n}");
            before = free(&server);
        }
        fan_out_cast_fail(&mut server, to, PLAYER, "You are stunned.".into());
        assert!(free(&server) < before, "their own refusal");
        before = free(&server);
        send_system_line(&mut server, PLAYER, "The world is being restarted.");
        assert!(free(&server) < before, "the server's word");
        // Whose coin is shared is told once, and has the next quarter to itself.
        before = free(&server);
        send_group_notice(&mut server, PLAYER, "Somebody set auto-split off.".into());
        assert!(free(&server) < before, "a group's notice");
        for _ in 0..10_000 {
            send_group_notice(&mut server, PLAYER, "Somebody set auto-split off.".into());
        }
        assert!(free(&server) >= NOTICE_ROOM - 2_048 && server.is_connected(PLAYER));
    }

    /// Whoever is sent a creature is told what is on it in the same breath, and
    /// nothing where there is nothing.
    #[test]
    fn a_creature_comes_into_view_with_what_is_on_it() {
        const VIEWER: ClientId = 7;
        let mut server = RenetServer::new(connection_config());
        let mut client = server.new_local_client(VIEWER);
        let now = Instant::now();
        let template = super::super::pet_templates::lookup("skeleton").expect("a skeleton");
        for owner in [None, Some(99)] {
            let mut entity = Entity::from_spawn(0, Vec3f::ZERO, template.clone(), now);
            if owner.is_some() {
                entity.id = super::super::entity::mint_pet_id();
                entity.owner = owner;
            }
            for held in [false, true] {
                if held {
                    entity.apply_cc(super::super::entity::ActiveCc::new_root(30.0));
                }
                fan_out_entity_spawn(&mut server, &[VIEWER], &entity);
                server
                    .process_local_client(VIEWER, &mut client)
                    .expect("the viewer's client");
                let mut told = Vec::new();
                while let Some(bytes) = client.receive_message(CHANNEL_SYSTEM) {
                    let (msg, _): (ServerWorldMsg, _) =
                        bincode::serde::decode_from_slice(&bytes, bincode::config::standard())
                            .expect("ours");
                    told.push(msg);
                }
                let (spawn, rest) = told.split_first().expect("the spawn");
                let of_its_kind = match owner {
                    None => {
                        matches!(spawn, ServerWorldMsg::EnemySpawn { id, .. } if *id == entity.id)
                    }
                    Some(_) => {
                        matches!(spawn, ServerWorldMsg::PetSpawn { id, .. } if *id == entity.id)
                    }
                };
                assert!(of_its_kind, "{spawn:?}");
                match rest {
                    [] => assert!(!held, "nobody was told it is rooted"),
                    [ServerWorldMsg::BuffSnapshot { target, buffs }] => {
                        assert!(held && *target == entity.id, "{buffs:?}");
                        assert_eq!(buffs.len(), 1);
                        assert_eq!(buffs[0].0, "Rooted");
                    }
                    other => panic!("{other:?}"),
                }
            }
        }
    }

    /// Whoever has invited somebody and not been answered is on the books as a
    /// group of one, and is told of no group; two are one.
    #[test]
    fn a_group_of_one_is_no_group_to_anybody() {
        let now = Instant::now();
        let mut server = RenetServer::new(connection_config());
        let mut connections = HashMap::new();
        for id in [1, 2] {
            server.add_connection(id);
            let conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
            connections.insert(id, conn);
        }
        let mut groups = GroupManager::new();
        let gid = groups.record_invite(1, 2);
        let free = |s: &RenetServer, id| s.channel_available_memory(id, CHANNEL_SYSTEM);
        let whole = free(&server, 1);
        let group = groups.group_of(1).expect("on the books");
        send_roster(&mut server, &connections, group, &[1]);
        assert_eq!(free(&server, 1), whole);
        assert_eq!(groups.accept(2, 1), Some(gid));
        fan_current_roster(&mut server, &connections, &groups, gid);
        assert!(free(&server, 1) < whole && free(&server, 2) < whole);
    }

    /// Somebody of `fuzzing::spawn` in the world, and what one message of
    /// theirs comes to.
    fn in_the_world(now: Instant) -> (RenetServer, PerConnection, ClientId) {
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
        (conn.ready, conn.in_world) = (true, true);
        let id = conn.char_id as ClientId;
        let mut server = RenetServer::new(connection_config());
        server.add_connection(id);
        (server, conn, id)
    }

    /// Somebody who may not cast can go on asking to as fast as they can send.
    /// They are answered each time; everybody else is told once, of the bar
    /// they had drawn, and of nothing where they had drawn none.
    #[test]
    fn a_refused_cast_is_others_business_only_once() {
        let now = Instant::now();
        let (mut server, mut conn, id) = in_the_world(now);
        let silence = super::super::buffs::ActiveBuff::new_silence("Hush".into(), 9.0, now);
        conn.active_buffs.push(silence);
        let cast = ClientWorldMsg::CastSpell {
            spell_name: "Smite".into(),
            target_id: None,
        };
        let broken_off = ClientWorldMsg::CastFailBroadcast {
            reason: "cancelled".into(),
        };
        for (what, answered) in [(cast, true), (broken_off, false)] {
            conn.cast_spell_name = "Smite".into();
            conn.cast_set_at = Some(now);
            for told_others in [true, false, false] {
                let before = server.channel_available_memory(id, CHANNEL_SYSTEM);
                let out = handle_message(&mut server, &mut conn, id, what.clone(), now);
                assert_eq!(
                    matches!(out, Outcome::CastFailFanOut { .. }),
                    told_others,
                    "{what:?}"
                );
                assert!(told_others || matches!(out, Outcome::Continue), "{what:?}");
                let after = server.channel_available_memory(id, CHANNEL_SYSTEM);
                assert_eq!(after < before, answered, "{what:?}: its caster");
                assert_eq!(conn.cast_set_at, None, "{what:?}: the bar is over");
            }
        }
    }

    /// /pvp goes off in its own time, counted from when that was first asked
    /// for and from the last blow of whoever asked; and turned on again it is
    /// on, with nothing left of the asking.
    #[test]
    fn pvp_goes_off_in_its_own_time() {
        let start = Instant::now();
        let (mut server, mut conn, id) = in_the_world(start);
        let after = |secs| start + std::time::Duration::from_secs(secs);
        for (at, on, is_on, off_at, what) in [
            (0, false, false, None, "it was not on"),
            (1, true, true, None, "on"),
            (2, false, true, Some(12), "asked"),
            (5, false, true, Some(12), "asked again"),
            (6, true, true, None, "on after all"),
            (7, false, true, Some(17), "and asked once more"),
        ] {
            let turn = ClientWorldMsg::PvpToggle { on };
            handle_message(&mut server, &mut conn, id, turn, after(at));
            let at = goes_off_at(&conn).map(|at| (at - start).as_secs());
            assert_eq!((conn.pvp_override_on, at), (is_on, off_at), "{what}");
        }
        // Whoever struck before they asked is out no later for it, and whoever
        // strikes in the last of the ten seconds has ten more.
        for (struck, off_at) in [(3, 17), (16, 26)] {
            conn.struck_a_player_at = Some(after(struck));
            assert_eq!(
                goes_off_at(&conn),
                Some(after(off_at)),
                "struck at {struck}"
            );
        }
        conn.pvp_off_at = None;
        assert_eq!(goes_off_at(&conn), None, "nobody asked");
    }

    /// A gem with nothing in it has nothing to forget, and nothing is written.
    #[test]
    fn an_empty_gem_is_not_written_down() {
        let now = Instant::now();
        let (mut server, mut conn, id) = in_the_world(now);
        conn.spell_gems.insert(2, "Smite".into());
        for written in [true, false] {
            let forget = ClientWorldMsg::ForgetSpell { gem: 2 };
            let out = handle_message(&mut server, &mut conn, id, forget, now);
            assert_eq!(matches!(out, Outcome::SpellGemsChanged { .. }), written);
            assert!(conn.spell_gems.is_empty());
        }
    }

    /// Talk takes a quarter of a channel at the most, so shouting never hides a
    /// health bar; and whoever told somebody something, or asked them into
    /// their group, hears it when it did not get there.
    #[test]
    fn talk_leaves_room_for_what_has_to_be_seen() {
        const PLAYER: ClientId = 7;
        let to = &[PLAYER];
        let longest = "\u{1F600}".repeat(MAX_CHAT_CHARS);
        for channel in [ChatChannel::Shout, ChatChannel::Say, ChatChannel::Tell] {
            let mut server = RenetServer::new(connection_config());
            server.add_connection(PLAYER);
            let free = |s: &RenetServer| s.channel_available_memory(PLAYER, CHANNEL_SYSTEM);
            let whole = free(&server);
            let mut heard = 0;
            while fan_out_chat_message(&mut server, to, "Somebody", channel, &longest) {
                heard += 1;
                assert!(heard < 1_000, "{channel:?} without end");
            }
            let used = whole - free(&server);
            assert!((15_000..18_000).contains(&used), "{channel:?}: {used}");
            assert!(!send_group_invited(
                &mut server,
                PLAYER,
                8,
                "Somebody".into()
            ));
            // What has to be seen has as much room again.
            let before = free(&server);
            fan_out_health_update(&mut server, to, 8, 1.0, 2.0);
            assert!(free(&server) < before, "a health bar after {channel:?}");
        }
        // Nobody to tell is nobody who missed it.
        let mut server = RenetServer::new(connection_config());
        assert!(fan_out_chat_message(
            &mut server,
            &[],
            "Somebody",
            ChatChannel::Say,
            "?"
        ));
        assert!(!fan_out_chat_message(
            &mut server,
            to,
            "Somebody",
            ChatChannel::Tell,
            "?"
        ));
    }

    proptest::proptest! {
        /// The decoder takes untrusted bytes straight off the network: no
        /// input may panic it (a panic in the world loop ends the server).
        #[test]
        fn random_bytes_never_panic_the_decoder(bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..4096)) {
            let _ = decode_client(&bytes, 0);
        }

        /// The same, starting from real messages with a few bytes changed:
        /// random bytes rarely get past the variant index, mutations do.
        #[test]
        fn mutated_messages_never_panic_the_decoder(
            text in ".{0,64}",
            flips in proptest::collection::vec((0usize..256, proptest::num::u8::ANY), 1..8),
        ) {
            let mut bytes = encode(&say(text));
            for (at, value) in flips {
                let i = at % bytes.len();
                bytes[i] = value;
            }
            let _ = decode_client(&bytes, 0);
        }
    }

    #[test]
    fn a_long_line_is_cut_to_the_character_cap() {
        let cut = truncate_to_chars("a".repeat(300), MAX_CHAT_CHARS);
        assert_eq!(cut.chars().count(), 250);
    }

    #[test]
    fn multibyte_characters_count_as_one_each() {
        // 2-byte é and 4-byte emoji: the cut keeps 250 whole characters, and
        // the shape that panicked the old byte slice (`text[..512]`) never
        // arises.
        let cut = truncate_to_chars("é".repeat(300), MAX_CHAT_CHARS);
        assert_eq!(cut, "é".repeat(250));
        let cut = truncate_to_chars("\u{1F600}".repeat(300), MAX_CHAT_CHARS);
        assert_eq!(cut, "\u{1F600}".repeat(250));
        let mixed = format!("{}é{}", "a".repeat(249), "b".repeat(10));
        assert_eq!(
            truncate_to_chars(mixed, MAX_CHAT_CHARS),
            format!("{}é", "a".repeat(249))
        );
    }

    #[test]
    fn short_text_is_untouched() {
        assert_eq!(
            truncate_to_chars("hello".to_string(), MAX_CHAT_CHARS),
            "hello"
        );
        let exactly = "x".repeat(250);
        assert_eq!(truncate_to_chars(exactly.clone(), MAX_CHAT_CHARS), exactly);
    }
}
