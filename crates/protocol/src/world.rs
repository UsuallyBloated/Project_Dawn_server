//! World-channel messages (bincode over UDP/renet).
//!
//! These types are the source of truth for the wire format, shared by the
//! server and the client's wire layer (gdext-net). Adding, removing, or
//! reordering variants is a protocol-version bump.
//!
//! Sessions: world packets carry the same 32-byte token issued by the
//! auth service, but as raw bytes instead of hex (saves 50%).

use serde::{Deserialize, Serialize};

/// renet `protocol_id` — bumped on any wire-format break.
/// Auth-minted ConnectTokens are signed with this; mismatch ⇒ token rejected.
///
/// PD_W0005 covers the Track 6 batch: server-authoritative player stats. The
/// server now owns HP/MP/Stamina (loaded from DB at spawn, mutated by regen,
/// combat and PvP, fanned out as `HealthUpdate` / `ManaUpdate` /
/// `StaminaUpdate`); `ClientWorldMsg::ResourceUpdate` is removed because the
/// authority flips and the client no longer broadcasts resources. One bump
/// per track; individual sub-task commits append new variants under this id.
///
/// PD_W0013: four-tier currency. `CoinsUpdate` now carries a `Coins`
/// (platinum/gold/silver/copper) instead of a single `i64`, a wire break.
///
/// PD_W0014: group loot rights + coin drops (client
/// docs/design/group_loot_and_coin.md). Adds the per-player `SetAutosplit`
/// intent; the rest of the track's wire bits (loot-mode / coin display /
/// roster mode / reject feedback) append variants under this same id as
/// they land. One bump for the whole track — client + server must rebuild
/// together.
///
/// PD_W0015: Banker NPC, slice 1 (coins). Adds the per-character bank wallet
/// over the wire — `BankDepositCoins` / `BankWithdrawCoins` / `BankExchange`
/// client intents and `BankSnapshot` / `BankRejected` server→client messages.
/// New variants append at the END of each enum (bincode encodes by positional
/// discriminant, so appending keeps every existing variant stable).
///
/// PD_W0016: Banker NPC, slice 2 (item storage). Adds the per-character item
/// vault (10 slots) and the account-shared vault (2 slots). New client intents
/// `BankStoreItem` / `BankWithdrawItem` and the server message `BankItemSnapshot`,
/// all appended at the END of their enums.
///
/// PD_W0017: Camp + linkdead, slice B (`/camp`). Adds the voluntary sit-gated
/// logout: client intents `Camp` / `CancelCamp` and the server confirm
/// `CampUpdate { remaining_secs, active }`, all appended at the END of their
/// enums.
///
/// PD_W0018: server-authoritative XP + leveling (corpse / resurrection epic,
/// Slice 0). The inert `LevelUp` is reshaped to carry `xp` / `xp_to_next`
/// alongside `new_level` (it had no encoder, so reshaping in place is safe),
/// `XpGained` now carries real `current` / `to_next`, and the client intent
/// `GrantQuestXp { amount }` (appended at the END of `ClientWorldMsg`) lets
/// client-tracked quests award xp through the server's authoritative path.
///
/// PD_W0019: corpse / resurrection Slice 1. Appends `ServerWorldMsg::CorpseSpawn
/// { corpse_id, owner_id, owner_name, pos }` so the client renders a player
/// corpse (body + "<name>'s corpse" nameplate) on death or when one loads into
/// AOI at boot. Despawn rides the existing `EntityDespawn`; corpse looting is
/// Slice 2.
///
/// PD_W0020: corpse / resurrection Slice 2 (loot your own corpse). Appends
/// `ServerWorldMsg::CorpseContents { corpse_id, items, coins }`, sent privately to
/// the owner only so the client can drive a loot window; taking reuses the
/// existing `LootItem` / `LootAll` intents keyed by corpse_id (no new client
/// intent). No wire change to those intents.
///
/// PD_W0021: monster orb -> corpse. Appends `creature_name: String` to the END of
/// the existing `LootBagSpawn` variant (append-only-safe — bincode encodes a
/// struct variant's fields positionally), so the client renders a dead-body
/// visual with a "<creature>'s corpse" nameplate instead of a golden orb. Empty
/// for a player-dropped public bag (no creature died -> keep the sack look).
///
/// PD_W0022: corpse / resurrection Slice 3 (Cleric + Paladin resurrection).
/// Appends `ClientWorldMsg::ResurrectAccept { corpse_id, accept }`, and
/// `ServerWorldMsg::ResurrectOffer { corpse_id, caster_name, xp_percent }` (sent
/// privately to the corpse owner) + a generic `ServerWorldMsg::Teleport { pos }`
/// that summons the owner to their corpse — all appended at the END of their enums.
///
/// PD_W0023: quests go online + server-authoritative. Appends
/// `ServerWorldMsg::KillCredit { mob_name }` (private quest kill credit to
/// whoever earned a kill — never the EntityDied broadcast, so bystanders get
/// none), `ClientWorldMsg::DevSpawnMob { .. }` (dev-gated Test Panel world-mob
/// spawn), and `ClientWorldMsg::CompleteQuest { quest_id }` (quest turn-in by
/// id; the server computes the reward from its own quest table and pays once
/// per character, ever — replaces `GrantQuestXp` for quests, which is now
/// dev-gated like HealSelf).
///
/// PD_W0024: quest phase 2 — objective STATE moves server-side. The server's
/// quest table gains per-quest objectives, kills are counted server-side in
/// `active_quests` (survives relog/restart), and turn-in requires every
/// objective met (closes the forged-`CompleteQuest`-without-kills hole).
/// Wires up the dormant scaffold variants `ClientWorldMsg::AcceptQuest` /
/// `AbandonQuest` (mid-enum, never sent before, so reuse is positionally
/// safe) and appends `ServerWorldMsg::QuestSnapshot` (journal seed on
/// EnterWorld) / `QuestProgress` (private per-increment) / `QuestRejected`
/// (visible accept/turn-in feedback) / `QuestCompleted` (turn-in success
/// confirm) at the END of that enum. `KillCredit` stays in the enum but is
/// no longer sent: `QuestProgress` replaces it as the journal driver.
///
/// PD_W0025: server-authoritative weapon procs. Appends
/// `ServerWorldMsg::ProcTriggered { attacker, target, proc_name, amount, crit,
/// dmg_type }` at the END of that enum — the server now rolls a weapon's
/// proc_chance on a landed melee swing and applies proc_damage itself (folded
/// into the same swing's death cascade), announcing it via this message so the
/// client renders the named "<proc> for N" hit. Replaces the old client-driven
/// proc (a second Attack the client sent, which double-hit and is now dropped by
/// the swing-rate limit).
///
/// Note: this ID is a wire *marker*, not the connection gate. The client takes
/// its `protocol_id` from the server-minted ConnectToken, so bumping it here does
/// NOT by itself refuse a stale client — an old client still connects and simply
/// ignores the unknown `ProcTriggered` (decode returns `Raw`, no crash). To
/// actually refuse an out-of-date client, raise the auth `min_client_version` at
/// deploy time alongside the new client build. (Since 2026-11-29 that minimum
/// is compiled into the server, `config::MIN_CLIENT_VERSION`, and the host's
/// setting can only raise it: raise the constant with the client's
/// `CLIENT_VERSION` whenever a change here is not a pure append.)
///
/// PD_W0026: `ConnectOk` gains `is_gm`, so the client learns its GM status from
/// the world handshake instead of caching it from the auth `LoginOk`.
/// PD_W0027: the cursor slot. `LootToCursor` joins the client intents, and
/// `"cursor"` becomes a valid location string on `MoveItem` / `EquipItem` /
/// `DropItem` / `UseConsumable` / `InventoryDelta` (strings, so no shape
/// change — the bump exists because an old server would drop the new intent
/// and an old client would not understand a cursor delta).
///
/// PD_W0028: the trade window, slice 1 (player to player;
/// docs/design/trade_window.md). Appends the trade intents
/// (`TradeRequest` / `TradeOfferItem` / `TradeRetrieveItem` /
/// `TradeOfferCoins` / `TradeAccept` / `TradeCancel`) at the END of
/// `ClientWorldMsg`, and the trade messages (`TradeOpened` /
/// `TradeOfferUpdate` / `TradeAcceptState` / `TradeClosed`) at the END of
/// `ServerWorldMsg`. Escrow is by LOCKING: offered items never leave the
/// owner's inventory until the single-transaction commit, and every offer
/// edit clears both accepts server-side. Both sides deploy together.
/// The same bump also gives `EnemySpawn` and `PetSpawn` a trailing
/// `replaces: Option<EntityId>`, so a charm landing or ending can say which
/// id the new one takes over and the client keeps its target (EQ's one
/// entity throughout). And it appends `HungerUpdate` after `TradeClosed`,
/// the owner's food and water counters for the hunger window
/// (docs/design/food_and_water.md section 8), then `PlayerJumped` after
/// that: the one-shot a client's real `Move.jumping` flag becomes for the
/// players who can see the jumper, so a jump no longer reads as a slide.
/// It also appends the dev-gated `DevDespawnEnemies` after `TradeCancel`, so
/// the Test Panel's "Despawn All Enemies" removes the mobs on the server
/// instead of only hiding them on one client; then the server-held spell bar
/// (`MemorizeStart` / `MemorizeFinish` / `ForgetSpell` / `SeedSpellGems` after
/// it, and `SpellGems` after `PlayerJumped`). `UseSkill`, declared but never
/// sent before, carries a `skill_name` now (the server resolves active
/// skills by name, as spells), and `SkillFail` is appended after `SpellGems`.
/// `StopSong` is appended after `SeedSpellGems` (the Bard song rework).
/// Factions and alignment (2026-10-23) append `Consider` and `DevSetFaction`
/// after `StopSong`, and `FactionUpdate` and `AlignmentUpdate` after
/// `SkillFail`.
///
/// PD_W0029: the facing (user, 2026-10-27). `Move` gains a trailing `yaw`,
/// the client's own body yaw, which the server stores and the `Position` fan
/// relays (it always carried a `yaw`; it was the login value forever), so
/// players turn on each other's screens. EQ and WoW both send the heading
/// with every movement packet. A shape change on a client intent, so both
/// sides deploy together. Riding the same bump (2026-10-30): `SlotRef` gains
/// a `Cursor` variant, appended last, so `SellItem` and `UseConsumable` can
/// name what the player holds (sell-from-cursor); `BankStoreItem` already
/// took `"cursor"` as a location string. The first hills (2026-11-04) append
/// the dev-gated `DevFling` after `DevSetFaction`.
///
/// PD_W0030: the ammo slot (user, 2026-11-13: an equip slot on the paperdoll,
/// EQ's shape, one arrow per shot). `EquipSlot` gains `Ammo`, appended last
/// (the slot index 9 rides the existing `EquipItem` / `UnequipItem` bytes and
/// the `"equip"` location; only the enum's domain grew). The DLL and the
/// server move together.
///
/// PD_W0031: group-mates' levels and classes (user, 2026-11-17: "Players
/// should see the class and level of their group mates"). `GroupRoster`'s
/// members become `GroupMember { id, name, level, class }` (a shape change
/// inside the Vec, not an append), and the server re-sends the roster to the
/// group whenever a member's level moves, up or down. Both sides move together.
///
/// PD_W0032: the vault in the cursor grammar (user, 2026-11-06 and 11-09: lift
/// from the vault, swap on an occupied cell, full bags in the bank).
/// `BankMoveItem` is appended at the END of `ClientWorldMsg`: one click on a
/// vault cell, lifting it into the hand or placing the hand into it, by the
/// same move, merge and swap law as every pair of inventory slots. A bag rests
/// in a vault slot WITH its contents, so `BankItemSnapshot` gains a trailing
/// `bag_entries` and `BankWithdrawItem` a trailing `inner_slot` (a quick
/// withdraw from inside a banked bag). Shape changes on both directions: both
/// sides move together.
/// Riding the same bump (user, 2026-11-29: "remove the dead wire messages"):
/// three `ClientWorldMsg` variants that were declared in the first scaffold
/// and never sent or handled are gone, `CancelCast` (a cancelled cast is the
/// client's own business: the server charges nothing until the release),
/// `StackAll` (a stack-all is a run of `MoveItem`s) and `TurnInQuest` (the
/// turn-in is `CompleteQuest`). They sat mid-enum, so every variant after
/// `UseSkill` moved up by one, two or three places: this is a removal, not an
/// append, and a wire layer built before it speaks a different language from
/// `UseConsumable` onward. Such a client cannot get into the world: its
/// `EnterWorld` byte is read as another variant and dropped, and every item,
/// coin, bank, vendor, trade and group intent is ignored outside the world
/// (worked out per message on 2026-11-29; a dragged item would otherwise have
/// read as `DestroyItem`). That is failing closed, not a refusal: the clean
/// refusal is the auth service's minimum client version, 0.3.0 from this
/// bump on (`config::MIN_CLIENT_VERSION` in the server crate).
///
/// PD_W0033: air and the Swimming skill (the client repo's
/// docs/design/water_and_swimming.md, slice 2). `BreathUpdate` is appended at
/// the END of `ServerWorldMsg`: the air a body has left, to its owner alone.
/// Swimming is the first skill of a fourth kind, `SkillKind::Utility`
/// (appended), so `SkillProgressSnapshot` gains a trailing `utility` list.
/// Riding the same bump, the pose relay (the client repo's
/// docs/design/pose_relay.md, user 2026-12-09): `PlayerPose` is appended
/// after `BreathUpdate`, telling the players who can see a character whether
/// it stands, crouches, sits, lies, swims or flies, and `Move` gains a
/// trailing `crouching` flag, the one stance only the client knows.
/// Both sides move together.
///
/// PD_W0034: the sea's fatigue (the client repo's docs/design/coast_and_ocean.md,
/// slice 3). `BreathUpdate` gains a trailing `fatigue` flag: the body is in the
/// open sea, where its bar drains whether its head is under or not. A trailing
/// field, so an older client reads the air and ignores the flag; the zone's
/// change raises the minimum client anyway. (The vehicles branch also took
/// PD_W0034 for its own messages; whichever of the two merges second takes
/// PD_W0035.)
///
/// PD_W0035: doors (the client repo's docs/design/interiors_and_doors.md).
/// `UseDoor` is appended to `ClientWorldMsg`: open a door, or shut it.
/// `DoorState` and `DoorStates` are appended to `ServerWorldMsg`: one
/// door's change to everyone in the world, and the doors standing open to a
/// player entering it. A door is named by its id, its place among the door
/// solids of the obstacle file both sides compile in or load, so the two
/// files must be the same bytes, which the raised minimum client sees to.
/// (The vehicles branch, which meant to take this number, takes the next.)
///
/// PD_W0036: vehicles (the client repo's docs/design/vehicles.md, slices 1a to
/// 1c, user 2026-12-12 to 12-14; player flight's `Dismount` and `PlayerMount`
/// never shipped and are replaced here, one bump). A vehicle is a server
/// entity with seats and, for some kinds, a deck to walk on, in an id range of
/// its own (`VEHICLE_ID_BASE`; the pet range now ends below it). `Board` and
/// `Disembark` are appended at the end of `ClientWorldMsg`, after `UseDoor` (a
/// deed item's `UseConsumable` summons or puts away the vehicle), and
/// `VehicleSpawn`, `VehiclePosition`, `PlayerAboard` and `PassengerPosition` at
/// the end of `ServerWorldMsg`, after `DoorStates`. `Move` gains a trailing
/// `frame`: what the mover's direction and facing are measured against.
/// `BreathUpdate` loses its `fatigue` flag, always false since 2026-12-17
/// (nothing tires a swimmer). Both sides move together.
pub const WORLD_PROTOCOL_ID: u64 = 0x5044_5f57_3030_3336; // "PD_W0036"

pub type EntityId = u64;

/// One row of a `GroupRoster` (PD_W0031): the member's id and name, their
/// level, and their base class name as the server holds it ("Warrior",
/// "Necromancer"). The client abbreviates the class for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMember {
    pub id: EntityId,
    pub name: String,
    pub level: u32,
    pub class: String,
}

/// A player wallet: four independent coin stacks at 100:1 ratios
/// (100 copper = 1 silver, 100 silver = 1 gold, 100 gold = 1 platinum).
///
/// The stacks are independent on purpose. A player may choose to hold raw
/// copper rather than its reduced form, and that choice carries a real weight
/// cost (encumbrance). Nothing here silently consolidates held coin: `spend`
/// breaks a higher coin into change only when the lower stacks can't cover the
/// cost, and `add_payout` deposits a vendor payout already reduced on *top* of
/// existing stacks. Wholesale re-minting is an explicit moneychanger action,
/// never a side effect of buying or selling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub struct Coins {
    pub platinum: i64,
    pub gold: i64,
    pub silver: i64,
    pub copper: i64,
}

impl Coins {
    /// Copper-equivalent value of one coin of each tier, indexed copper→platinum.
    const TIER_VALUE: [i64; 4] = [1, 100, 10_000, 1_000_000];

    pub const ZERO: Coins = Coins {
        platinum: 0,
        gold: 0,
        silver: 0,
        copper: 0,
    };

    /// Total wallet value expressed in copper.
    pub fn total_copper(self) -> i64 {
        self.copper
            .saturating_add(self.silver.saturating_mul(Self::TIER_VALUE[1]))
            .saturating_add(self.gold.saturating_mul(Self::TIER_VALUE[2]))
            .saturating_add(self.platinum.saturating_mul(Self::TIER_VALUE[3]))
    }

    /// The fully-reduced (minimal-coin) representation of a copper amount.
    /// Used for fresh payouts and as a correctness fallback — never to
    /// silently rewrite a player's existing holdings.
    pub fn from_copper(mut amount: i64) -> Coins {
        if amount < 0 {
            amount = 0;
        }
        let platinum = amount / Self::TIER_VALUE[3];
        amount %= Self::TIER_VALUE[3];
        let gold = amount / Self::TIER_VALUE[2];
        amount %= Self::TIER_VALUE[2];
        let silver = amount / Self::TIER_VALUE[1];
        amount %= Self::TIER_VALUE[1];
        Coins {
            platinum,
            gold,
            silver,
            copper: amount,
        }
    }

    pub fn can_afford(self, cost_copper: i64) -> bool {
        cost_copper <= self.total_copper()
    }

    /// Copper value of one coin of `tier` (0 = copper … 3 = platinum).
    pub const fn tier_value(tier: u8) -> i64 {
        Self::TIER_VALUE[tier as usize]
    }

    /// Count held in `tier` (0 = copper … 3 = platinum).
    pub fn tier_count(self, tier: u8) -> i64 {
        match tier {
            0 => self.copper,
            1 => self.silver,
            2 => self.gold,
            _ => self.platinum,
        }
    }

    /// True if any tier is negative. Used to reject malformed client amounts
    /// (a deposit/withdraw of a negative stack would otherwise mint coin).
    pub fn has_negative(self) -> bool {
        self.platinum < 0 || self.gold < 0 || self.silver < 0 || self.copper < 0
    }

    /// Per-tier "holds at least `other` in every tier" — the affordability
    /// check before a deposit/withdraw of specific tier amounts.
    pub fn has_at_least(self, other: Coins) -> bool {
        self.platinum >= other.platinum
            && self.gold >= other.gold
            && self.silver >= other.silver
            && self.copper >= other.copper
    }

    /// Per-tier sum — credit specific tier amounts on top of existing stacks
    /// without re-reducing (unlike `add_payout`). For bank deposit/withdraw.
    /// Saturating to match the overflow-safe discipline of `total_copper` /
    /// `add_payout` (a tier never wraps to a negative balance).
    /// Pay the VALUE of `want` out of this purse, whatever tiers that takes.
    /// Returns false and leaves the purse untouched if it cannot be afforded.
    ///
    /// The four tiers are independent stacks, so a plain per-tier check refuses
    /// to pay 6 silver from a purse holding 5 silver and 10 gold, and refuses to
    /// pay 1 gold from a purse of 100 silver. Both read to a player as a bug
    /// rather than as a rule. Money is money: what matters is whether the purse
    /// is worth enough, and `spend` already works out the coins, breaking a
    /// larger one and scattering the change back down when it has to. 10 gold
    /// paying 5 silver leaves 9 gold 95 silver.
    ///
    /// The distinction that does matter is CONSENT, not direction. Converting
    /// coin the player asked to move is just carrying out the request. Silently
    /// re-denominating coin they are merely holding is not, which is why corpse
    /// loot returns its tiers exactly as they were left.
    pub fn pay_value_of(&mut self, want: Coins) -> bool {
        if want.has_negative() {
            return false;
        }
        self.spend(want.total_copper())
    }

    pub fn add_each(self, other: Coins) -> Coins {
        Coins {
            platinum: self.platinum.saturating_add(other.platinum),
            gold: self.gold.saturating_add(other.gold),
            silver: self.silver.saturating_add(other.silver),
            copper: self.copper.saturating_add(other.copper),
        }
    }

    /// Per-tier difference; caller must ensure `has_at_least(other)` first.
    /// Saturating for the same overflow-safety reason as `add_each`.
    pub fn sub_each(self, other: Coins) -> Coins {
        Coins {
            platinum: self.platinum.saturating_sub(other.platinum),
            gold: self.gold.saturating_sub(other.gold),
            silver: self.silver.saturating_sub(other.silver),
            copper: self.copper.saturating_sub(other.copper),
        }
    }

    /// Banker tier exchange (slice 1): convert up to `qty` coins of `from_tier`
    /// into `to_tier` in place, value-preserving (0% fee for MVP). Up-conversions
    /// convert the whole-multiple part and leave any remainder in `from_tier`
    /// (150 copper → 1 silver + 50 copper); down-conversions always divide
    /// evenly. Touches only the two tiers involved — no silent consolidation of
    /// the rest of the wallet. Returns Err (wallet untouched) on same/invalid
    /// tier, zero qty, insufficient `from_tier`, or too little to make even one
    /// target coin.
    pub fn exchange(&mut self, from_tier: u8, to_tier: u8, qty: u32) -> Result<(), &'static str> {
        if from_tier == to_tier {
            return Err("pick two different coin tiers");
        }
        if from_tier > 3 || to_tier > 3 {
            return Err("invalid coin tier");
        }
        if qty == 0 {
            return Err("nothing to convert");
        }
        let qty = qty as i64;
        if self.tier_count(from_tier) < qty {
            return Err("not enough of that coin to convert");
        }
        let from_v = Self::TIER_VALUE[from_tier as usize];
        let to_v = Self::TIER_VALUE[to_tier as usize];
        let value = qty.saturating_mul(from_v);
        let to_count = value / to_v;
        if to_count == 0 {
            // Less than one target coin's worth (e.g. 50 copper → silver).
            return Err("not enough of that coin to make even one of the target");
        }
        // Convert the whole-multiple part; the remainder (always a whole number
        // of `from_tier` coins) stays put. Value is preserved exactly (0% fee
        // for MVP — a future fee would deduct from `to_count` here per
        // currency.md's bands).
        let remainder_in_from = (value % to_v) / from_v;
        let consumed = qty - remainder_in_from;
        self.adjust_tier(from_tier, -consumed);
        self.adjust_tier(to_tier, to_count);
        Ok(())
    }

    fn adjust_tier(&mut self, tier: u8, delta: i64) {
        match tier {
            0 => self.copper = self.copper.saturating_add(delta),
            1 => self.silver = self.silver.saturating_add(delta),
            2 => self.gold = self.gold.saturating_add(delta),
            _ => self.platinum = self.platinum.saturating_add(delta),
        }
    }

    /// Spend `cost` copper-equivalents, disturbing the wallet as little as
    /// possible: spend low coins first (shedding heavy copper), breaking a
    /// single higher coin into change only when the lower stacks fall short.
    /// A deliberate copper hoard is therefore left intact by unrelated
    /// purchases. Returns false and leaves the wallet untouched if the player
    /// can't afford it.
    pub fn spend(&mut self, cost: i64) -> bool {
        let total = self.total_copper();
        if cost < 0 || total < cost {
            return false;
        }
        // Mutable working copy indexed copper→platinum; commit only on success.
        let mut counts = [self.copper, self.silver, self.gold, self.platinum];
        let mut remaining = cost;
        for i in 0..4 {
            if remaining == 0 {
                break;
            }
            let val = Self::TIER_VALUE[i];
            let whole = (remaining / val).min(counts[i]);
            counts[i] -= whole;
            remaining -= whole * val;
            // Sub-`val` remainder: break one coin of this tier and scatter the
            // change back down into the lower tiers.
            if remaining > 0 && remaining < val && counts[i] > 0 {
                counts[i] -= 1;
                let mut change = val - remaining;
                remaining = 0;
                for j in (0..i).rev() {
                    counts[j] += change / Self::TIER_VALUE[j];
                    change %= Self::TIER_VALUE[j];
                }
            }
        }
        if remaining > 0 {
            // Greedy couldn't settle (shouldn't happen once affordable);
            // guarantee correctness by reducing the remainder.
            *self = Coins::from_copper(total - cost);
            return true;
        }
        self.copper = counts[0];
        self.silver = counts[1];
        self.gold = counts[2];
        self.platinum = counts[3];
        true
    }

    /// Deposit a vendor/quest payout — reduced to minimal coins — on top of the
    /// existing stacks. Existing stacks are not re-reduced.
    pub fn add_payout(&mut self, amount_copper: i64) {
        let p = Coins::from_copper(amount_copper.max(0));
        self.platinum = self.platinum.saturating_add(p.platinum);
        self.gold = self.gold.saturating_add(p.gold);
        self.silver = self.silver.saturating_add(p.silver);
        self.copper = self.copper.saturating_add(p.copper);
    }
}

/// A coin amount a client asked to move, known to hold no negative tier.
/// Client messages carry plain `Coins`, the signed wallet type, and a forged
/// negative amount would mint coin at the bank or take it from a trade
/// partner. The server converts each one once, where the message is handled,
/// and the steps that move coin take only this type, so none of them can
/// forget the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoinAmount(Coins);

/// A coin amount with a negative tier: only a modified client sends one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegativeCoins;

impl TryFrom<Coins> for CoinAmount {
    type Error = NegativeCoins;

    fn try_from(coins: Coins) -> Result<Self, NegativeCoins> {
        if coins.has_negative() {
            Err(NegativeCoins)
        } else {
            Ok(Self(coins))
        }
    }
}

impl CoinAmount {
    pub const ZERO: CoinAmount = CoinAmount(Coins::ZERO);

    pub fn get(self) -> Coins {
        self.0
    }
}
pub type Sequence = u32;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
#[repr(u8)]
pub enum DamageType {
    Physical = 0,
    Fire,
    Ice,
    Lightning,
    Arcane,
    Holy,
    Nature,
    Spirit,
    Shadow,
    Poison,
}

/// Track 18.1 — passive skill kind. Server fans
/// `SkillProgressUpdate` per advance and `SkillProgressSnapshot` once
/// on enter-world to seed the client's display cache. Mirrors the
/// four GDScript autoloads (WeaponSkills, ArmorSkills, CastingSkills,
/// UtilitySkills). `Utility` (PD_W0033) holds the skills that are neither
/// a weapon's, an armor's nor a caster's: Swimming is the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum SkillKind {
    Weapon = 0,
    Armor = 1,
    Casting = 2,
    Utility = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub enum ChatChannel {
    Say,
    Ooc,
    Group,
    Tell,
    Guild,
    Raid,
    Auction,
    System,
    // Added in PD_W0011. Kept at the end so existing variants' bincode
    // discriminants stay stable.
    Shout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub enum EquipSlot {
    Weapon,
    Offhand,
    Head,
    Chest,
    Legs,
    Feet,
    Hands,
    Ring,
    Neck,
    /// PD_W0030: the quiver. Only an ammo-typed item goes here; a bow shot
    /// takes one from it (`world/tick/melee.rs`). Appended last.
    Ammo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub enum SlotRef {
    BaseSlot {
        idx: u8,
    },
    BagSlot {
        base: u8,
        slot: u8,
    },
    EquipSlot(EquipSlot),
    /// PD_W0029: the cursor slot, what the player holds (the `"cursor"`
    /// location of `MoveItem`), for selling and eating from the hand.
    /// Appended last: the encoding is positional.
    Cursor,
}

// ─── Client → Server ─────────────────────────────────────────────────────

/// Where the sender of a `Move` has its own body, which is what the Move's
/// direction and facing are measured against (PD_W0036). The server decides
/// where every body is; for about a round trip after that has changed (a
/// seat taken, a deck left) the Moves made for the old place are still on
/// their way, and the server takes no direction and no facing from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub enum MoveFrame {
    /// On its feet, swimming or in the air: the world's frame.
    #[default]
    World,
    /// In a seat aboard a vehicle, the helm among them: the world's frame.
    Seat,
    /// On its feet on a vehicle's deck: the vehicle's own frame (-z ahead of
    /// it, the facing 0 when the body looks the way the vehicle heads).
    Deck,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub enum ClientWorldMsg {
    // Connection
    Connect {
        session_token: [u8; 32],
        char_id: u64,
        client_version: String,
    },
    Disconnect,
    Heartbeat,

    // Movement
    Move {
        sequence: Sequence,
        direction: Vec3,
        jumping: bool,
        /// The body's facing (Godot `rotation.y`, radians). Cosmetic: the
        /// server stores it for the `Position` fan and reads it into nothing.
        yaw: f32,
        /// PD_W0033: the body is crouched. Cosmetic: the server reads it into
        /// the pose it tells other players (`PlayerPose`) and into nothing
        /// else; the crouch's slower walk is already a shorter `direction`.
        crouching: bool,
        /// PD_W0036: what `direction` and `yaw` are measured against.
        frame: MoveFrame,
    },

    // Combat (intent only — server resolves outcomes)
    SetTarget {
        target_id: Option<EntityId>,
    },
    /// Track 6 sub-task 2 — player → server attack intent. The client
    /// no longer computes the damage roll; it picks the target and
    /// reports which weapon is equipped (so the server can read
    /// damage_min/max + skill from its items table) and whether the
    /// swing came from the main hand or offhand. The server runs the
    /// full formula (STR/DEX bonus + weapon range + crit + offhand
    /// multiplier) and fans `Hit` with the authoritative amount. An
    /// empty `weapon_path` or unknown path falls back to bare-handed
    /// damage (1-4 + STR bonus).
    Attack {
        target_id: EntityId,
        weapon_path: String,
        is_offhand: bool,
        dmg_type: DamageType,
    },
    /// Track 6 sub-task 3b — server-authoritative spell cast. Carries
    /// `spell_name` (lookup key for the server's spells.toml table)
    /// and the chosen target id. SELF target ignores target_id; ENEMY /
    /// AOE require a valid target. Server validates mana cost +
    /// target type + range + target liveness, applies the
    /// authoritative damage / heal, and fans Hit + HealthUpdate /
    /// HealthUpdate(self) + ManaUpdate. `spell_id` is reserved for
    /// future numeric-id resolution; today the server keys by name.
    CastSpell {
        spell_name: String,
        target_id: Option<EntityId>,
    },
    /// Use an active skill (Backstab, Shield Bash, Hide, Feign Death, ...),
    /// keyed by name like `CastSpell` (client-authority audit item 6,
    /// 2026-10-19). The server owns the whole thing: the class gate, the
    /// cooldown, the stamina, the swing roll and the skill's multiplier,
    /// and the effect (a stun on the target, a hide, an evade or an absorb
    /// on the user, a feign death). A damage skill needs `target_id`; a
    /// SELF skill ignores it. A refusal costs nothing and answers with
    /// `SkillFail`. Replaces the never-sent `skill_id: u32` form under the
    /// same unshipped PD_W0028.
    UseSkill {
        skill_name: String,
        target_id: Option<EntityId>,
    },

    // Track 13.2 inventory ops live further down. The scaffolded
    // SlotRef-based MoveItem / EquipItem / UnequipItem / DropItem
    // variants were never wired (the GDScript side has no bincode
    // encoder for tagged enums); Track 13.2 uses string-based
    // locations instead.
    UseConsumable {
        slot: SlotRef,
    },

    // World interaction
    Interact {
        entity_id: EntityId,
    },
    DialogueResponse {
        node_id: String,
        choice_idx: u32,
    },
    BuyItem {
        vendor_id: EntityId,
        item_name: String,
        qty: u32,
    },
    SellItem {
        slot: SlotRef,
        qty: u32,
    },
    LootItem {
        bag_id: EntityId,
        slot: u32,
    },
    LootAll {
        bag_id: EntityId,
    },
    /// PD_W0027 — ground pickup: take the ONLY item stack in a loot bag
    /// onto the cursor slot (the item rides the mouse until placed).
    /// The server refuses unless the bag holds exactly one stack and
    /// zero coin, the looter's cursor is empty, and the same range /
    /// loot-rights / round-robin gates as `LootItem` pass.
    LootToCursor {
        bag_id: EntityId,
    },

    // Quests
    /// PD_W0024 — accept a quest so the server starts counting its objectives
    /// (a dormant scaffold variant until then; reusing it is positionally
    /// safe because it was never sent). Sent when the player takes a quest
    /// from NPC dialogue. The server validates (known id, level_req met, not
    /// already active, not already completed, active-quest cap) and on
    /// failure answers `QuestRejected`; success is silent (the client already
    /// added the quest optimistically). `giver_id` is unused for now — NPCs
    /// aren't server entities yet; send 0 (giver/proximity validation comes
    /// with the faction system).
    AcceptQuest {
        quest_id: String,
        giver_id: EntityId,
    },
    /// PD_W0024 — drop an active quest: the server forgets the quest and its
    /// objective progress (re-accepting later starts from zero; the permanent
    /// completion record is untouched, so no repeat payout opens up). Also a
    /// reused dormant scaffold variant.
    AbandonQuest {
        quest_id: String,
    },

    // Crafting & gathering
    StartCombine {
        recipe_id: String,
        station_id: EntityId,
    },
    StartMining {
        node_id: EntityId,
    },
    StartSkinning {
        corpse_id: EntityId,
    },

    // Social
    Chat {
        channel: ChatChannel,
        text: String,
        // Only populated for `ChatChannel::Tell`. Server looks the
        // target up by name and fans `ChatMessage` to that one
        // connection. Other channels ignore this field.
        target_name: Option<String>,
    },
    /// Request the equipment snapshot of another in-world player. Server
    /// validates source is in-world, looks up the target by char_id,
    /// and replies privately with `InspectResult`. Bag contents are not
    /// included — only the paperdoll slots are public.
    InspectPlayer {
        target_char_id: i64,
    },
    Sit,
    Stand,
    BindAtCurrentLocation,

    // Group
    GroupInvite {
        name: String,
    },
    GroupAcceptInvite {
        from: u64,
    },
    GroupLeave,
    GroupKick {
        name: String,
    },

    /// Track 12 Piece A — player issues a command to their pet.
    /// `command` is one of the values in `pet_command` (Attack=2,
    /// Back=3 are the MVP set; Follow/Guard/Sit reserved for future
    /// behaviours). `target_id` is required for Attack (enemy id);
    /// ignored for the others.
    PetCommand {
        command: u8,
        target_id: Option<EntityId>,
    },

    /// Track 13.2 — player requests to move an inventory entry from
    /// `src` to `dst`. The wire shape uses string `location` to
    /// stay future-proof against bag / equip locations added in
    /// later sub-tasks; for 13.2 only `'base'` is honoured server-
    /// side. The server validates source occupancy + destination
    /// empty / same-stack semantics, mutates, and fans
    /// `InventoryDelta` for each affected slot.
    MoveItem {
        src_location: String,
        src_slot: u32,
        dst_location: String,
        dst_slot: u32,
    },

    /// Track 13.2.b — split `count` items off the src stack into
    /// dst. Dst must be empty or hold the same item_path; on merge
    /// the dst count saturates rather than overflowing.
    SplitStack {
        src_location: String,
        src_slot: u32,
        dst_location: String,
        dst_slot: u32,
        count: u32,
    },

    /// Track 13.2.b — drop `count` of the entry at `(location, slot)`
    /// at the player's feet. `count == 0` drops the whole stack.
    /// Server creates a single-stack `LootBag` at the caster's pos
    /// and fans `LootBagSpawn` via the existing FFA loot pipeline.
    DropItem {
        location: String,
        slot: u32,
        count: u32,
    },

    /// Track 15.1 — destroy `count` of the entry at `(location, slot)`
    /// outright. `count == 0` destroys the whole stack. Distinct from
    /// `DropItem`: no loot bag is spawned, the item is gone. Used by
    /// the trash cell / Destroy button UI to remove items the player
    /// doesn't want without polluting the ground with despawning bags.
    DestroyItem {
        location: String,
        slot: u32,
        count: u32,
    },

    /// Track 13.3 — equip the item at `(src_location, src_slot)`
    /// into paperdoll slot `equip_slot`. `equip_slot` matches the
    /// existing `protocol::world::EquipSlot` enum order (weapon=0,
    /// offhand=1, head=2, chest=3, legs=4, feet=5, hands=6, ring=7,
    /// neck=8). If the paperdoll slot is occupied, the existing
    /// item is moved into `src_slot` (swap).
    EquipItem {
        src_location: String,
        src_slot: u32,
        equip_slot: u8,
    },

    /// Track 13.3 — unequip the item in paperdoll slot `equip_slot`
    /// into `(dst_location, dst_slot)`. If dst is occupied, the
    /// swap moves the dst item into the paperdoll slot (subject to
    /// the same byte-range validation — item-vs-slot validation is
    /// deferred until the server-side item registry lands).
    UnequipItem {
        equip_slot: u8,
        dst_location: String,
        dst_slot: u32,
    },

    // GM
    GmCommand {
        line: String,
    },

    // (Track 6 removed `ResourceUpdate`. The server now owns HP/MP/Stamina:
    // resources load from DB at character spawn, regen ticks on the server,
    // damage / heals route through Attack / CastSpell / UseSkill intents.
    // Server fans out `HealthUpdate` / `ManaUpdate` / `StaminaUpdate` on
    // every threshold-crossing change. Clients render only — the typed
    // signals on the client are unchanged.)

    // Sent by the client when the player clicks "Enter World" in the lobby
    // (i.e. the game scene actually loads). Server gates EntitySpawn fan-out
    // on this — peers don't see a player's body until they've left the
    // lobby. App-Connect alone is no longer enough to render to peers, but
    // it's still enough to receive ConnectOk and prepare PlayerStats.
    EnterWorld,

    // Track 4 sub-task 2: owning-client → server broadcasts of the local
    // player's casting state. Server relays as CastStart / CastComplete /
    // CastFail on the reliable system channel. Targeted peers render a
    // cast bar in their HUD target frame for the duration. CastFail covers
    // both cancel-by-interrupt and cancel-by-movement; "reason" is
    // human-readable but not currently displayed.
    CastStartBroadcast {
        spell_name: String,
        duration: f32,
    },
    CastCompleteBroadcast {
        spell_name: String,
    },
    CastFailBroadcast {
        reason: String,
    },

    // Track 4 sub-task 3: full buff list snapshot. Fired on every
    // BuffManager.buffs_changed. Snapshot rather than add/remove deltas
    // — simpler logic, can't desync if a message ever drops. ~10 buffs ×
    // ~30 B each = ~300 B per change on the reliable channel; trivial.
    BuffSnapshotBroadcast {
        buffs: Vec<(String, f32)>,
    },

    // Dev-only (the Test Panel): relay a made-up hit / miss / evade to peers
    // as combat text. They change no HP. Real combat is the server's own
    // (Attack, spells, mobs) and reaches clients as ServerWorldMsg::Hit etc.;
    // since 2026-10-19 the server ignores these from anyone without dev
    // commands, because a forged Hit stood its target up.
    HitBroadcast {
        target: EntityId,
        amount: i32,
        crit: bool,
        dmg_type: DamageType,
    },
    MissBroadcast {
        target: EntityId,
    },
    EvadeBroadcast {
        target: EntityId,
    },

    // Track 4 sub-task 5 / Track 6: the dying client notifies the server
    // that its HP hit zero. Server zeroes conn.hp (fans HealthUpdate(0)
    // so peer HUDs / RemotePlayer bars drop) and fans EntityDied to
    // in_world peers. The respawning client follows up with `Respawn`
    // once its local respawn timer elapses (Track 6 split the variants
    // because the resource-fanout-on-respawn used to ride ResourceUpdate
    // and that's removed now).
    DeathBroadcast,
    /// Track 6: the dying client's local respawn timer has elapsed and
    /// it's alive again. Server resets conn.hp/mp/stamina to the
    /// authoritative max values from the DB and fans HealthUpdate /
    /// ManaUpdate / StaminaUpdate so peer RemotePlayer bars stand back
    /// up. No payload — the server owns the max values and the timing.
    /// Sub-task 3 will lift death/respawn detection fully server-side
    /// (PvP death + timer-driven revive), at which point this becomes
    /// either an ACK or goes away.
    Respawn,

    /// Track 6 sub-task 3 — client tells the server its current total
    /// armor class (AGI/4 + sum of equipped armor with skill bonuses)
    /// whenever equipment changes. Server caches per-PerConnection and
    /// applies AC/(AC+100) reduction to incoming damage in the same
    /// shape `autoloads/combat.gd::receive_player_damage` uses. Cheaty
    /// (client can claim 9999 armor) but matches Track 6's transitional
    /// trust model; full server-side equipment + skill tracking lands
    /// with inventory authority.
    EquipUpdate {
        armor: i32,
    },

    /// Track 6 sub-task 3 — dev /pvp toggle. Flips the
    /// `pvp_override_on` flag on the sender's PerConnection. Two
    /// players with the flag on can damage each other via the
    /// `combat::can_attack` chokepoint; otherwise PvP attacks fan Miss.
    /// Future duel-accept / PvP-zone / PvP-server rules will layer over
    /// the same flag.
    PvpToggle {
        on: bool,
    },

    /// Track 6 sub-task 3 dev intent — client requests the server to
    /// subtract `amount` from its own HP. Routes through the same
    /// damage path PvP and (future) spell-damage use so the regen
    /// fan-out + death detection are exercised end-to-end. Cheaty by
    /// definition; existing only behind the /damage chat command.
    DamageSelf {
        amount: i32,
    },

    /// Track 6 sub-task 3 dev intent — client requests the server to
    /// add `amount` to its own HP (capped at max_hp). Mirror of
    /// `DamageSelf` for verifying that server-applied heals stick. Will
    /// be replaced by proper `CastSpell` handling once the spell table
    /// is server-side.
    HealSelf {
        amount: i32,
    },

    /// Dev intent — credit exact per-tier coin stacks (no reduction; a
    /// 1,000-copper grant arrives as 1,000 raw copper, which is the point
    /// for encumbrance testing). Backs the Test Panel money buttons; gated
    /// on `is_dev` like HealSelf / DamageSelf. Server replies with the
    /// authoritative CoinsUpdate.
    GiveCoins {
        platinum: i64,
        gold: i64,
        silver: i64,
        copper: i64,
    },

    /// PD_W0014 — per-player `/autosplit` toggle. Sets the sender's
    /// `autosplit` flag: on (default) splits coin they loot among the
    /// nearby group in Round Robin; off keeps it all for the looter.
    /// See client docs/design/group_loot_and_coin.md.
    SetAutosplit {
        on: bool,
    },

    /// PD_W0014 — leader sets the group's loot distribution mode
    /// (`groups::LootMode`: 0 = Round Robin, 1 = Free-for-all). Ignored
    /// from non-leaders. The server re-fans `GroupRoster` with the new
    /// mode on success.
    SetGroupLootMode {
        mode: u8,
    },

    /// PD_W0014 — current leader hands leadership to `new_leader` (a
    /// member char_id). Ignored from non-leaders or for a non-member
    /// target; the server re-fans `GroupRoster` on success. (Fixes the
    /// pre-existing launcher-mode gap where leadership pass was local-only.)
    PassLeadership {
        new_leader: u64,
    },

    /// PD_W0015 — Banker, slice 1. Move `coins` (per-tier amounts) from the
    /// sender's carried wallet into their bank. Server validates non-negative
    /// + affordable, then fans `CoinsUpdate` (wallet) + `BankSnapshot` (bank).
    BankDepositCoins {
        coins: Coins,
    },
    /// PD_W0015 — Banker, slice 1. Move `coins` from the bank back to the
    /// carried wallet. Server validates the bank holds them.
    BankWithdrawCoins {
        coins: Coins,
    },
    /// PD_W0015 — Banker, slice 1. Convert `qty` coins of `from_tier` into
    /// `to_tier` on the carried wallet (tiers 0 = copper … 3 = platinum).
    /// Up-conversion must be a whole multiple of the target tier; 0% fee MVP.
    BankExchange {
        from_tier: u8,
        to_tier: u8,
        qty: u32,
    },

    /// PD_W0016 — Banker, slice 2. Quick-transfer (deposit) the WHOLE stack at
    /// `(src_location, src_slot)` in the player's inventory into a bank item
    /// vault: `shared = false` is the 10-slot per-character vault, `true` is the
    /// 2-slot account-shared vault. The server merges into same-item stacks then
    /// claims free vault slots; any remainder stays in inventory. The location
    /// may be `"cursor"` (slot 0): the held stack. Since PD_W0032 the vault's
    /// room includes the inner slots of the bags banked in it. A BAG is refused
    /// from anywhere: a bag goes into the vault by hand (`BankMoveItem`), which
    /// takes its contents along.
    BankStoreItem {
        src_location: String,
        src_slot: u32,
        shared: bool,
    },
    /// PD_W0016 — Banker, slice 2. Quick-transfer (withdraw) the whole stack at
    /// `vault_slot` back into the player's inventory (`shared` selects which
    /// vault). The server merges into inventory; a remainder with no room stays
    /// in the vault. PD_W0032: `inner_slot` names an inner slot of the bag
    /// banked in `vault_slot` instead of the slot itself; a bag itself is
    /// refused (it leaves by hand, `BankMoveItem`).
    BankWithdrawItem {
        shared: bool,
        vault_slot: u32,
        inner_slot: Option<u32>,
    },

    /// PD_W0017 — Camp, slice B. Begin a voluntary `/camp` logout. The server
    /// gates it on the player being seated (`is_sitting`) and runs a ~30 s
    /// countdown (`CAMP_SECS`), cancelled if the player stands/moves or takes
    /// damage; on completion the server logs the player out cleanly. No payload.
    Camp,
    /// PD_W0017 — Camp, slice B. Abort an in-progress `/camp` countdown. No-op
    /// if the player is not currently camping. No payload.
    CancelCamp,

    /// PD_W0018 — server-authoritative XP, Slice 0. Quests are still tracked
    /// client-side, so the client reports a completed quest's xp reward here
    /// and the server applies it through its authoritative leveling path
    /// (`world::progression::award_xp`). Kept to a primitive so the GDScript
    /// client can encode it. As trusted as today's client-only quest xp; quest
    /// turn-ins move server-side in a later track.
    GrantQuestXp {
        amount: i32,
    },

    /// PD_W0022 — corpse / resurrection Slice 3. The dead player's response to a
    /// `ResurrectOffer` on their corpse. `accept = false` declines. The server
    /// re-validates (corpse still exists, owner in range / in-world, not already
    /// resurrected) before summoning + refunding xp.
    ResurrectAccept {
        corpse_id: EntityId,
        accept: bool,
    },

    /// PD_W0023 — dev-only (requires the server's PD_DEV_CMDS gate, like
    /// HealSelf): ask the server to spawn a REAL world mob near the requester.
    /// Backs the Test Panel spawn buttons in launcher mode so dev-spawned
    /// monsters are true world creatures (server combat, XP, loot, corpse,
    /// quest kill credit) instead of client-local puppets the server can't see.
    DevSpawnMob {
        name: String,
        level: u32,
        hp: f32,
        dmg: i32,
        speed: f32,
        aggro: f32,
    },

    /// PD_W0023 — quest turn-in by id. Replaces the raw `GrantQuestXp{amount}`
    /// for quests (which let a client name its own reward — one forged packet
    /// was an instant level cap). The server looks the id up in its own quest
    /// table, computes the XP itself (tier% x band(level_req)), and records the
    /// completion so a quest pays once per character, ever (also kills the
    /// relog + re-turn-in farm). `GrantQuestXp` survives dev-gated for the
    /// Test Panel leveling buttons.
    CompleteQuest {
        quest_id: String,
    },

    // ── PD_W0028 — the trade window (docs/design/trade_window.md) ──
    /// Open a trade with `target_id` (a player char id). Sent by the
    /// holding-click path; the server validates target is a connected,
    /// alive, in-range PLAYER with no session of their own, then opens
    /// instantly for both (decided: EQ-style, no accept prompt).
    TradeRequest {
        target_id: EntityId,
    },
    /// Place the stack at `(from_location, from_slot)` into my side's
    /// `window_slot` (0..8). The server re-reads the slot from ITS
    /// inventory (the client never names an item path) and LOCKS it in
    /// place; `"cursor"` as the source first parks the held stack into an
    /// empty inventory slot so the hand frees for the next pickup.
    TradeOfferItem {
        window_slot: u8,
        from_location: String,
        from_slot: u32,
    },
    /// Clear my side's `window_slot`: the referenced inventory slot
    /// unlocks where it sits (escrow-by-locking means nothing moves).
    TradeRetrieveItem {
        window_slot: u8,
    },
    /// Absolute per-tier coin offer (the four independent stacks).
    /// Validated against the live wallet at offer time and again at
    /// commit inside the tick.
    TradeOfferCoins {
        coins: Coins,
    },
    /// Press Trade. Both sides accepted -> commit (one db transaction).
    TradeAccept,
    /// Close the window. Also implied by range, death, zone, disconnect.
    TradeCancel,

    /// Dev-only, gated and audited like `DevSpawnMob`: remove every unowned
    /// enemy in the requester's view (their AOI neighbourhood) from the
    /// world. Backs the Test Panel's "Despawn All Enemies", which used to
    /// free only the client's own nodes while the server kept the mobs. Pays
    /// nothing, drops nothing; camp mobs respawn on their camp's timer.
    DevDespawnEnemies,

    // ── The server-held spell bar (client-authority audit fix 5) ──
    /// Begin memorizing `spell_name` into `gem` (0-based). The server checks
    /// the caster sits, the gem is unlocked at their level and the spell is
    /// theirs to cast, and remembers when it began.
    MemorizeStart {
        gem: u8,
        spell_name: String,
    },
    /// The memorize bar ran out on the client. The server fills the gem only
    /// if the memorize it began has run its time with the caster seated
    /// throughout, charging half the spell's mana; it answers with SpellGems.
    MemorizeFinish,
    /// Empty a gem. Free.
    ForgetSpell {
        gem: u8,
    },
    /// The bar this character already had on the player's machine (index =
    /// gem, "" = empty), accepted once, for a character the server has never
    /// held a bar for; every spell is checked as a memorize would check it.
    SeedSpellGems {
        gems: Vec<String>,
    },
    /// Stop the song being sung (the Bard song rework, 2026-10-20): the
    /// server pulses a bard's one active song itself, so a client that wants
    /// it to end (re-clicking the song, `/stopsong`) says so instantly instead
    /// of singing it again. No-op when nothing is sung.
    StopSong,
    /// Consider a target (factions, 2026-10-23): an NPC by its `npcs.toml`
    /// id or display name, or a mob by entity id. The server answers with EQ's con line
    /// (the faction phrase from this character's standing with the target's
    /// faction, then the level phrase) on the System channel. Only the
    /// phrase travels, never a standing.
    Consider {
        npc_id: Option<String>,
        target_id: Option<EntityId>,
    },
    /// Dev-gated (GM only, audited like `DevSpawnMob`): set this character's
    /// OWN standing with one faction to an absolute value, clamped. The GM
    /// faction panel's slider. A plain account's request is ignored silently.
    DevSetFaction {
        faction_id: String,
        standing: f32,
    },
    /// Dev-gated (GM only, audited like `DevSpawnMob`): lift this character
    /// `height` metres straight up and let it fall, so a landing can be seen
    /// anywhere, the flat world included. The fall is the ordinary one
    /// (`fall.rs`): the landing costs what a fall from that height costs. A
    /// plain account's request, and a height that is not finite or not in
    /// (0, `MAX_FLING_HEIGHT`], is ignored silently.
    DevFling {
        height: f32,
    },
    /// PD_W0032 — the vault in the cursor grammar: one click on a cell of an
    /// item vault (`shared` selects which). The cell is vault slot
    /// `vault_slot`, or with `inner_slot` an inner slot of the bag banked in
    /// it. `to_cursor = true` lifts the cell into the hand; `false` places
    /// what the hand holds into the cell. Either way the law is the one every
    /// pair of inventory slots follows: an empty side takes the stack, the
    /// same item merges up to its stack size (the rest stays put), a different
    /// item swaps. A bag moves with its contents. Refused for a bag into a
    /// banked bag, and for a NO DROP item (loose or inside a bag) into the
    /// shared vault. The server answers with `InventoryDelta`s for the hand
    /// and a `BankItemSnapshot`, or a `BankRejected`. Appended last.
    BankMoveItem {
        shared: bool,
        vault_slot: u32,
        inner_slot: Option<u32>,
        to_cursor: bool,
    },
    /// PD_W0035 — work a door: `open` is how the player wants it, so two
    /// people who open the same door at once do not shut it again. The server
    /// decides (alive, within reach of it with no wall between, nobody
    /// standing in the doorway when it is to shut) and answers with a
    /// `DoorState` to everyone, or a line saying why not. A door already so,
    /// or an id that names no door, is left alone.
    UseDoor {
        door: u16,
        open: bool,
    },
    /// PD_W0036 — go aboard a vehicle, or to another place aboard it:
    /// `vehicle` is its entity id and `seat` the seat wanted (0 is the helm,
    /// whose occupant drives), `ANY_SEAT` for the server's choice, or
    /// `ON_DECK` to get up out of a seat onto the deck of a vehicle that has
    /// one. The server refuses out of reach or through a wall, in a fight,
    /// onto a full or fast-moving vehicle, and answers with `PlayerAboard` or
    /// a refusal line. Appended last.
    Board {
        vehicle: EntityId,
        seat: u8,
    },
    /// PD_W0036 — leave the vehicle this player is aboard. The server lets
    /// it only where the vehicle is low over a spot a body may be set down
    /// on, puts the body there (a `Teleport`), and answers with `PlayerAboard`
    /// (no vehicle) or a refusal line. Appended last.
    Disembark,
}

/// `Board::seat` for "whichever seat the server picks".
pub const ANY_SEAT: u8 = 255;
/// `Board::seat` and `PlayerAboard::seat` for "on the deck, in no seat".
pub const ON_DECK: u8 = 254;

// ─── Server → Client ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KickCode {
    SessionExpired,
    Restart,
    BannedNow,
    DuplicateLogin,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuestStatus {
    Active,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServerWorldMsg {
    // Connection
    /// Sent once after the app-layer `Connect` handshake completes. Carries
    /// the local player's identity (name/race/class/level) so the game can
    /// initialize PlayerStats before changing to the world scene — without
    /// this, launcher-mode characters spawn classless and can't cast or use
    /// skills. The server is authoritative on these fields (loaded from DB
    /// in `CharacterSpawn`); the launcher doesn't need to relay them.
    ConnectOk {
        player_id: EntityId,
        name: String,
        race: String,
        class: String,
        level: u32,
        /// PD_W0026 — whether this account holds GM. The client previously
        /// cached this from the AUTH LoginOk, which meant any path into the
        /// world that skipped the login screen (the retired standalone launcher,
        /// or re-entering the login scene with a live session) left the client
        /// believing it was not a GM while the server knew otherwise. Sending it
        /// on the world handshake makes it authoritative and path-independent.
        /// Display-gating only: every dev command is gated server-side on the
        /// is_gm bit in the signed token, never on this.
        is_gm: bool,
    },
    Kick {
        reason: String,
        code: KickCode,
        reconnect_after_secs: Option<u32>,
    },
    Heartbeat,

    // Entity replication
    EntityDespawn {
        id: EntityId,
    },
    /// Identity payload for a player (or in future, any entity) appearing in
    /// the recipient's AOI. Sent on the reliable system channel; ongoing
    /// `Position` broadcasts stay lean.
    EntitySpawn {
        id: EntityId,
        name: String,
        race: String,
        class: String,
        level: u32,
        pos: Vec3,
        yaw: f32,
    },
    Position {
        id: EntityId,
        pos: Vec3,
        vel: Vec3,
        yaw: f32,
        sequence: Sequence,
    },

    // Stats / resources
    HealthUpdate {
        id: EntityId,
        hp: f32,
        max_hp: f32,
    },
    ManaUpdate {
        id: EntityId,
        mp: f32,
        max_mp: f32,
    },
    StaminaUpdate {
        id: EntityId,
        stamina: f32,
        max: f32,
    },
    CoinsUpdate {
        coins: Coins,
    },
    XpGained {
        amount: i32,
        current: i32,
        to_next: i32,
    },
    /// PD_W0018 — server-authoritative leveling. Sent privately to a player
    /// whose level changed (up on xp gain, or DOWN on a death penalty). Carries
    /// the authoritative new level plus xp into it + that level's band; the
    /// client sets the level, mirrors the bar, and applies the matching
    /// intrinsic stat deltas locally. New max pools arrive via the resource fan.
    LevelUp {
        new_level: u32,
        xp: i32,
        xp_to_next: i32,
    },
    AlignmentChanged {
        score: i32,
        tier: String,
    },

    // Combat events
    Hit {
        attacker: EntityId,
        target: EntityId,
        amount: i32,
        crit: bool,
        dmg_type: DamageType,
    },
    Miss {
        attacker: EntityId,
        target: EntityId,
    },
    Evade {
        attacker: EntityId,
        target: EntityId,
    },
    EntityDied {
        id: EntityId,
    },

    // Buffs
    BuffApplied {
        target: EntityId,
        buff_id: String,
        duration: f32,
    },
    BuffRemoved {
        target: EntityId,
        buff_id: String,
    },
    HotTick {
        target: EntityId,
        amount: i32,
        source: String,
    },
    DotTick {
        target: EntityId,
        amount: i32,
        source: String,
    },
    /// Track 4 sub-task 3: full buff list for `target`. Replaces any
    /// previous BuffApplied/Removed-style tracking the client had for
    /// this entity. Empty Vec means "no buffs". Same wire shape as
    /// ClientWorldMsg::BuffSnapshotBroadcast but with an explicit target
    /// so the receiver knows which peer to render.
    BuffSnapshot {
        target: EntityId,
        buffs: Vec<(String, f32)>,
    },

    // Casting. `spell_name` instead of a numeric id — we don't have a stable
    // spell-id table on either side yet, and the reliable system channel
    // makes the string cost negligible. A future track can add a SpellDefinitions
    // numeric id table and tighten the wire if it ever matters.
    // Since 2026-10-30 the server relays only spells it knows, under its own
    // name and at its own cast time (`duration`), and a cancelled cast's
    // `CastFail` carries a fixed reason: nothing a client wrote reaches a
    // peer's screen through these.
    CastStart {
        caster: EntityId,
        spell_name: String,
        duration: f32,
    },
    CastComplete {
        caster: EntityId,
        spell_name: String,
    },
    CastFail {
        caster: EntityId,
        reason: String,
    },
    Cooldown {
        spell_or_skill_id: u32,
        remaining: f32,
        total: f32,
    },

    // World
    TimeOfDay {
        hour: f32,
    },

    // Chat
    ChatMessage {
        speaker: String,
        channel: ChatChannel,
        text: String,
        lang: String,
    },

    /// Reply to `ClientWorldMsg::InspectPlayer`. `slots` is a list of
    /// `(equip_slot_discriminant, item_path)` pairs for each occupied
    /// paperdoll slot on the inspected player. The unequipped slots
    /// are omitted; client renders those as "—".
    InspectResult {
        target_char_id: i64,
        target_name: String,
        slots: Vec<(u8, String)>,
    },

    // System
    Error {
        code: String,
        msg: String,
    },
    BroadcastMessage {
        msg: String,
    },

    // Track 5: server-authoritative enemies.
    //
    // Enemy entities live entirely server-side; the client renders broadcasts
    // and never invents enemy state. Entity-id namespace is partitioned so
    // enemy ids never collide with player char_ids: enemies start at
    // `protocol::world::ENEMY_ID_BASE` (1_000_000_000).
    //
    // `EnemySpawn` carries the mob's identity + initial state in one shot,
    // analogous to `EntitySpawn` for players. Ongoing position/HP updates
    // reuse the generic `Position` / `HealthUpdate` variants. Death goes
    // out as `EntityDied` then a delayed `EntityDespawn` after the corpse
    // linger.
    EnemySpawn {
        id: EntityId,
        mob_name: String,
        level: u32,
        max_hp: f32,
        hp: f32,
        pos: Vec3,
        yaw: f32,
        /// The id this entity takes over, when it is the same creature under
        /// a new id: a charmed pet handed back as an enemy. `None` for every
        /// ordinary spawn. The client moves its target across on a match.
        replaces: Option<EntityId>,
    },
    /// Server-authoritative aggro replication. Broadcast on target switch
    /// only (not per tick) — enough for "the mob turned on the healer!"
    /// awareness without exposing the full aggro table on the wire.
    /// `target = None` means de-aggro (returning to spawn / leash).
    EntityTarget {
        id: EntityId,
        target: Option<EntityId>,
    },

    // Track 5 sub-task 4 — loot bag fan-out. Server owns the loot table
    // and rolls on enemy death; broadcasts the bag's identity + items +
    // pos. Re-broadcast on every state change (item removed) so the
    // wire shape stays snapshot-style (matches BuffSnapshot). Bag ids
    // live in their own partition above the enemy range so the client
    // can route by id alone. EntityDespawn handles the despawn side.
    LootBagSpawn {
        bag_id: EntityId,
        pos: Vec3,
        items: Vec<(String, u32)>,
        /// PD_W0014 — coin sitting on the corpse, shown in the loot
        /// window. Credited (split or whole) to the looter on the first
        /// loot action and then zeroed; a re-snapshot carries the update.
        coins: Coins,
        /// PD_W0021 — the dead creature's display name. The client renders a
        /// body with a "<name>'s corpse" nameplate instead of a golden orb.
        /// EMPTY for a player-dropped public bag (no creature died), which
        /// keeps the old sack visual. Appended last to stay wire-compatible.
        creature_name: String,
    },
    /// Private message — sent only to the client whose `LootItem` /
    /// `LootAll` intent landed. Carries one stack the looter just claimed
    /// so the client adds it to local inventory. Bag-wide state changes
    /// go out as `LootBagSpawn` (full snapshot) to every in_world peer
    /// simultaneously.
    LootGranted {
        item_path: String,
        count: u32,
    },
    /// PD_W0014 — private notice that a loot attempt was refused: the
    /// looter isn't in the owning group, or it isn't their turn in Round
    /// Robin. The client shows `reason` in the combat log.
    LootRejected {
        reason: String,
    },

    /// Track 6 sub-task 5 — server forwards a pending group invite
    /// to the invitee. Client shows an accept/reject dialog. The
    /// invitee responds with `ClientWorldMsg::GroupAcceptInvite
    /// { from: from_id }` to join, or just lets the invite expire.
    GroupInvited {
        from_id: EntityId,
        from_name: String,
    },
    /// Track 6 sub-task 5 — full group roster update. Fanned to every
    /// online group member whenever membership changes (invite
    /// accepted, member left, member kicked, leader changed) and, since
    /// PD_W0031, whenever a member's level changes. Empty `members` means
    /// the group dissolved (last remaining member receives this as their
    /// cleanup signal).
    GroupRoster {
        group_id: u64,
        leader_id: EntityId,
        members: Vec<GroupMember>,
        /// PD_W0014 — the group's loot distribution mode
        /// (`groups::LootMode` as u8: 0 = Round Robin, 1 = Free-for-all).
        /// Carried on every roster so members always see the current mode.
        loot_mode: u8,
    },
    /// Track 6 — damage-shield reflect notification. Fanned when a
    /// player's DamageShield buff (Thorns / Spellshield) reflects
    /// damage back at an attacker. The defender's client uses this
    /// to log "X took N damage from your <shield_name>"; the
    /// attacker's client renders the floating number as well.
    DamageShieldTrigger {
        defender: EntityId,
        attacker: EntityId,
        amount: i32,
        shield_name: String,
    },

    /// Track 11 — server announces a player-owned pet at `pos`.
    /// `id` is in the reserved pet partition (`>= PET_ID_BASE`) so
    /// the client can route by id alone. `owner` is the summoner's
    /// char_id (always `< ENEMY_ID_BASE`). Ongoing position / HP /
    /// death broadcasts reuse the generic `Position` /
    /// `HealthUpdate` / `EntityDied` / `EntityDespawn` variants.
    PetSpawn {
        id: EntityId,
        owner: EntityId,
        pet_name: String,
        level: u32,
        max_hp: f32,
        hp: f32,
        pos: Vec3,
        yaw: f32,
        /// The id this pet takes over: the enemy a charm just converted.
        /// `None` for a summon. See `EnemySpawn::replaces`.
        replaces: Option<EntityId>,
    },

    /// Track 13.2 — full inventory snapshot. Fanned privately to the
    /// owning client on EnterWorld so they see their persisted items
    /// from `character_items` rendered into their UI immediately.
    /// `entries` is parallel arrays of (location, slot, item_path,
    /// count); the client projects into its `Inventory.base_slots` /
    /// `bag_contents` / `Equipment.equipped` shapes as appropriate.
    InventorySnapshot {
        entries: Vec<(String, u32, String, u32)>,
    },

    /// Track 13.2 — incremental inventory mutation. Fanned privately
    /// to the owning client when the server adds, removes, or moves
    /// an entry (loot grant, MoveItem, drop, equip). `item_path =
    /// None` means the slot is now empty; otherwise the slot now
    /// holds `(item_path, count)`. Slot-by-slot framing keeps the
    /// wire shape stable across single-slot operations and bulk ones
    /// (a swap fans two Deltas, a drop fans one).
    InventoryDelta {
        location: String,
        slot: u32,
        item_path: Option<String>,
        count: u32,
    },

    /// Track 18.1 — single-skill advance event. Fanned privately when
    /// a `skills::try_advance` roll lands. `new_score` is the post-
    /// increment value; the client computes the cap locally from
    /// class + level.
    SkillProgressUpdate {
        kind: SkillKind,
        key: String,
        new_score: u32,
    },

    /// Track 18.1 — full skill score snapshot. Fanned privately once
    /// on enter-world to seed the client's skill autoload caches
    /// (the GDScript `_skills` dicts). Each list is parallel arrays of
    /// (key, score) for the corresponding `SkillKind`. PD_W0033: `utility`
    /// is appended (Swimming).
    SkillProgressSnapshot {
        weapon: Vec<(String, u32)>,
        armor: Vec<(String, u32)>,
        casting: Vec<(String, u32)>,
        utility: Vec<(String, u32)>,
    },

    /// PD_W0014 — private one-line group notice shown in the recipient's
    /// combat log. Currently fanned when a group member toggles
    /// `/autosplit` (transparency: it affects whether the group shares
    /// coin from that member's loots). Fanned to the toggler's group-mates
    /// only; the toggler gets their own echo locally.
    ///
    /// Appended at the end of the enum: bincode encodes the variant by
    /// positional index, so new server→client variants go last to keep
    /// every existing variant's discriminant stable (same rule the
    /// PD_W0011 `Shout` / `ChatChannel` additions followed).
    GroupNotice {
        text: String,
    },

    /// PD_W0015 — Banker, slice 1. The recipient's current bank balance
    /// (four-tier wallet). Fanned privately when the player opens the bank and
    /// after each deposit/withdraw. The carried wallet uses `CoinsUpdate`.
    BankSnapshot {
        coins: Coins,
    },
    /// PD_W0015 — Banker, slice 1. A bank action was refused (e.g. you don't
    /// hold that coin, or a non-whole conversion). The client logs `reason`.
    BankRejected {
        reason: String,
    },

    /// PD_W0016 — Banker, slice 2. Full contents of one item vault (`shared`
    /// selects per-character vs account-shared). `entries` is `(slot, item_path,
    /// count)` for filled slots only. The vaults are tiny (10 / 2 slots), so a
    /// full snapshot is re-fanned after each store/withdraw (and on enter-world)
    /// rather than per-slot deltas — same approach as the coin `BankSnapshot`.
    /// PD_W0032: `bag_entries` is `(vault slot, inner slot, item_path, count)`
    /// for what the bags banked in the vault hold (a bag is an `entries` row;
    /// its contents are here).
    BankItemSnapshot {
        shared: bool,
        entries: Vec<(u32, String, u32)>,
        bag_entries: Vec<(u32, u32, String, u32)>,
    },

    /// PD_W0017 — Camp, slice B. Server confirm for the `/camp` countdown so the
    /// client display stays authoritative. Sent when a camp starts
    /// (`active = true`, `remaining_secs = CAMP_SECS`) and when it ends
    /// (`active = false`, on cancel by stand/move/damage). On *completion* the
    /// server logs the player out (a clean disconnect), so the client never sees
    /// an `active = false` for the success case — the disconnect is the signal.
    CampUpdate {
        remaining_secs: u32,
        active: bool,
    },

    /// PD_W0019 — corpse / resurrection Slice 1. A player corpse spawned in AOI
    /// (on death or boot-loaded). `owner_id` is the dead player's char_id (so the
    /// client can tell if it's its own corpse); `owner_name` labels the
    /// "<name>'s corpse" nameplate. `corpse_id` is minted from the loot-bag id
    /// partition; despawn rides the shared `EntityDespawn`. No items on the wire
    /// yet (render-only) — Slice 2 adds looting.
    CorpseSpawn {
        corpse_id: EntityId,
        owner_id: EntityId,
        owner_name: String,
        pos: Vec3,
    },

    /// PD_W0020 — corpse / resurrection Slice 2. A corpse's contents, sent
    /// PRIVATELY to the OWNER only (peers see the body via `CorpseSpawn` but never
    /// the gear list). Snapshot-style: re-sent in full after each partial loot so
    /// the owner's open loot window refreshes. The client drives a loot window off
    /// this; taking items reuses the existing `LootItem` / `LootAll` intents keyed
    /// by `corpse_id` (same id partition as loot bags).
    CorpseContents {
        corpse_id: EntityId,
        items: Vec<(String, u32)>,
        coins: Coins,
    },

    /// PD_W0022 — corpse / resurrection Slice 3. A Cleric/Paladin cast a
    /// resurrection on this corpse; offer it to the corpse's owner (sent PRIVATELY
    /// to them). `xp_percent` is for the prompt text only — the server computes the
    /// real refund from the corpse's stored lost xp on accept.
    ResurrectOffer {
        corpse_id: EntityId,
        caster_name: String,
        xp_percent: u32,
    },

    /// PD_W0022 — server-authoritative forced reposition (used by a resurrection to
    /// summon the living player to their corpse). The client snaps its local player
    /// to `pos`; peers see the move via the normal position fan.
    Teleport {
        pos: Vec3,
    },
    /// PD_W0023 — quest kill credit, sent PRIVATELY to whoever earned XP for a
    /// kill (the solo killer, a pet's owner, or each online group member on the
    /// XP split), never broadcast. The client feeds `mob_name` to
    /// `QuestManager.notify_kill` so "kill N X" objectives advance online. Kept
    /// separate from the public `EntityDied` broadcast precisely so a bystander
    /// who merely witnessed the death does NOT get quest credit.
    KillCredit {
        mob_name: String,
    },

    /// PD_W0024 — full quest-journal seed, sent PRIVATELY once on EnterWorld.
    /// `active` is `(quest_id, per-objective progress counts)` for every quest
    /// the character has accepted but not completed; `completed` is every
    /// quest id that has ever paid out (so the client can grey out re-offers
    /// instead of letting the player redo a quest for zero XP). This is what
    /// makes the journal survive relog and server restart.
    QuestSnapshot {
        active: Vec<(String, Vec<i32>)>,
        completed: Vec<String>,
    },

    /// PD_W0024 — one objective counter moved, sent PRIVATELY to the quest
    /// holder (each group member tracks their own progress). `count` is the
    /// new absolute value, not a delta, so a dropped packet self-heals on the
    /// next increment. Replaces `KillCredit` as the online journal driver —
    /// the server counts kills now, the client just renders.
    QuestProgress {
        quest_id: String,
        objective_index: u32,
        count: i32,
    },

    /// PD_W0024 — an Accept/Abandon/CompleteQuest was refused (unknown id,
    /// level too low, already completed, objectives incomplete, ...). The
    /// client prints `reason` to the combat log — a redo attempt now gets a
    /// visible line instead of silently paying nothing. `rollback` is true
    /// ONLY for accept-phase rejections: it tells the client to undo the
    /// optimistic journal add (the server never started tracking this quest).
    /// A turn-in rejection sends `rollback = false` so the client keeps the
    /// still-tracked active entry (the server did NOT string-match reasons —
    /// it knows which action it refused).
    QuestRejected {
        quest_id: String,
        reason: String,
        rollback: bool,
    },

    /// PD_W0024 — a turn-in succeeded and paid out (the XP itself rides the
    /// usual `XpGained` / `LevelUp`). Private to the turn-in-er. The client
    /// flips its journal entry to COMPLETED off this, never optimistically —
    /// the server may have rejected the turn-in instead.
    QuestCompleted {
        quest_id: String,
    },

    /// PD_W0025 — a weapon proc fired on a landed melee swing. The server rolls
    /// proc_chance + applies proc_damage itself (folded into the swing's own
    /// damage/death), then sends this so the client renders the named proc hit
    /// ("<proc_name> for <amount>", elemental flash by `dmg_type`). Private to
    /// the attacker (their outgoing damage), like the `You hit X` lines.
    ProcTriggered {
        attacker: EntityId,
        target: EntityId,
        proc_name: String,
        amount: i32,
        crit: bool,
        dmg_type: DamageType,
    },

    // ── PD_W0028 — the trade window (docs/design/trade_window.md) ──
    /// A trade session opened; sent to both parties (instant open).
    TradeOpened {
        partner_id: EntityId,
        partner_name: String,
    },
    /// Full state of ONE side's offer after any edit — full-state per
    /// update, not deltas: a tiny payload with no desync class. `mine`
    /// tells the recipient whether this is their own side or the
    /// partner's. Slots are `(item_path, count)`, empty string = empty.
    TradeOfferUpdate {
        mine: bool,
        slots: Vec<(String, u32)>,
        coins: Coins,
    },
    /// Accept flags after any change (every offer edit clears both).
    TradeAcceptState {
        you: bool,
        them: bool,
    },
    /// The session ended. `committed` distinguishes a successful trade
    /// from a cancel; `reason` is the human-readable why for chat.
    TradeClosed {
        committed: bool,
        reason: String,
    },
    /// Food and water, the hunger window: the owner's two counters in
    /// seconds of fullness, the cap, and how many counter-seconds run off per
    /// real second right now (the race's rate while alive in the world, 0
    /// while dead). To the owner ONLY: on entering the world, after any eat
    /// or drink, on a stage change, on death and on respawn, and otherwise
    /// about once a minute. The client runs its bars down between sends; the
    /// bars are a picture, the server's regen gate is the rule.
    HungerUpdate {
        hunger_secs: f32,
        thirst_secs: f32,
        cap_secs: f32,
        drain_per_sec: f32,
    },
    /// A player began a jump: the rising edge of `Move.jumping`, relayed
    /// once to the players who can see them (never back to the jumper), at
    /// most once per `JUMP_RELAY_MIN_INTERVAL`. Cosmetic only: each client
    /// plays its own hop on the jumper's body, and the server never moves
    /// anyone for it (XZ stays the server's, Y stays zero), so a forged
    /// flag can make a player look silly and nothing more.
    PlayerJumped {
        id: EntityId,
    },
    /// The character's memorized spell bar as the server holds it (index =
    /// gem, "" = empty): on entering the world and after every change. The
    /// client's bar adopts it. `seeded` false means the server has never
    /// held a bar for this character, so the client may offer its own once
    /// (`SeedSpellGems`).
    SpellGems {
        gems: Vec<String>,
        seeded: bool,
    },
    /// The server refused a `UseSkill`, privately to its sender: the reason
    /// for the chat line, and the skill's name so the client drops the
    /// cooldown it started optimistically (the server stamped none). A
    /// refused skill costs nothing.
    SkillFail {
        skill_name: String,
        reason: String,
    },
    /// One faction standing, to its owner only (factions, 2026-10-23): on
    /// entering the world (one per faction the character has moved), after
    /// every change, and after a `DevSetFaction`. `standing` is the number
    /// the faction's NPCs see; `level` its con level, 0 Scowls to 8 Ally.
    FactionUpdate {
        faction_id: String,
        name: String,
        standing: f32,
        level: u8,
    },
    /// The character's alignment score as the server holds it, to its owner
    /// only: on entering the world and whenever it has moved a hundredth of
    /// a point or crossed a tier since the last send (a spell's delta is far
    /// under that, so a cast alone fans nothing).
    AlignmentUpdate {
        score: f32,
    },
    /// PD_W0033 — the air a body has left, to its owner alone: `air_secs` of
    /// `full_secs` (what its Swimming skill gives it). Sent on entering the
    /// world, about twice a second while the air is not full, and when it
    /// fills or runs out. The server keeps the air and deals the drowning;
    /// the client only draws the bar.
    BreathUpdate {
        air_secs: f32,
        full_secs: f32,
    },
    /// PD_W0033 — what a player is doing, as the server works it out from
    /// its own state (the pose relay): to the players who can see them,
    /// never to the player, when it changes (at most once per
    /// `POSE_RELAY_MIN_INTERVAL`), and after the `EntitySpawn` that shows
    /// them to a newcomer when it is not `Standing`. Cosmetic: nothing reads
    /// it back.
    PlayerPose {
        id: EntityId,
        pose: Pose,
    },
    /// PD_W0035 — a door has opened or shut, whoever or whatever worked it
    /// (a player, a mob, its own ten seconds running out): to every player
    /// in the world.
    DoorState {
        door: u16,
        open: bool,
    },
    /// PD_W0035 — every door standing open, to a player entering the world;
    /// all the others are shut. Sent when none is open too, so a client
    /// coming back after a drop forgets the ones it knew.
    DoorStates {
        open: Vec<u16>,
    },
    /// PD_W0036 — a vehicle comes into view (or is summoned in view): its id
    /// (at or above `VEHICLE_ID_BASE`), its kind (a row of the vehicle table
    /// both sides hold: "griffon", "ornithopter", "gyrocopter"), its owner's
    /// character id, and where it is: `pos` is the centre of its hull's base
    /// and `yaw` its heading. It leaves view, or ends, with the ordinary
    /// `EntityDespawn`. Sent before the spawn of anyone aboard it.
    VehicleSpawn {
        id: EntityId,
        kind: String,
        owner: EntityId,
        pos: Vec3,
        yaw: f32,
    },
    /// PD_W0036 — where a vehicle is, to the players who can see it: every
    /// tick while it is driven, a keepalive while it is parked. `sequence`
    /// only rises (a watcher's interpolation); `driver_ack` is the sequence
    /// of the driver's last Move the server took into this position (the
    /// driver's own prediction), 0 with nobody at the helm. On the position
    /// channel: it may arrive before the `VehicleSpawn` it belongs to.
    VehiclePosition {
        id: EntityId,
        pos: Vec3,
        yaw: f32,
        sequence: u32,
        driver_ack: u32,
    },
    /// PD_W0036 — which vehicle a player is aboard and in which seat (0 the
    /// helm, `ON_DECK` on its deck), or `vehicle: None` when they are on foot
    /// again. To the player and to the players who can see them, when it
    /// changes, and after the `EntitySpawn` that shows someone aboard to a
    /// newcomer. While aboard, a player has no `Position` of their own: they
    /// are where their seat is, or at `deck_pos` facing `deck_yaw` on the deck
    /// (in the vehicle's frame, as `PassengerPosition` carries on from here;
    /// zeros for a seat).
    PlayerAboard {
        id: EntityId,
        vehicle: Option<EntityId>,
        seat: u8,
        deck_pos: Vec3,
        deck_yaw: f32,
    },
    /// PD_W0036 — where a player on a vehicle's deck is, in place of a
    /// `Position`: `deck_pos` and `deck_yaw` in the vehicle's own frame (+x to
    /// its right, -z ahead, y up from its hull's base), so a passenger stays
    /// on the deck on every screen however the vehicle moves. To the players
    /// who can see them when it changes, with a keepalive; to the player
    /// themself every tick. `sequence` is that of their last Move the server
    /// has heard, as `Position`'s is. On the position channel: it may arrive
    /// before the `PlayerAboard` it belongs to. Appended last.
    PassengerPosition {
        id: EntityId,
        vehicle: EntityId,
        deck_pos: Vec3,
        deck_yaw: f32,
        sequence: u32,
    },
}

/// A player's stance as other players see it (`PlayerPose`). The server
/// picks the first that holds, in the order of [`Pose::ALL`]'s reverse:
/// flying, swimming, lying (a feign death), sitting, crouching, standing.
/// Death is not a pose: `EntityDied` and the corpse say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pose {
    Standing,
    Crouching,
    Sitting,
    Lying,
    Swimming,
    Flying,
}

impl Pose {
    /// Every pose, in wire order.
    pub const ALL: [Pose; 6] = [
        Pose::Standing,
        Pose::Crouching,
        Pose::Sitting,
        Pose::Lying,
        Pose::Swimming,
        Pose::Flying,
    ];

    /// The lowercase name the client is given ("standing", "sitting" ...).
    pub fn as_str(self) -> &'static str {
        match self {
            Pose::Standing => "standing",
            Pose::Crouching => "crouching",
            Pose::Sitting => "sitting",
            Pose::Lying => "lying",
            Pose::Swimming => "swimming",
            Pose::Flying => "flying",
        }
    }
}

/// First entity id reserved for server-spawned enemies. Player char_ids are
/// minted by the auth service well below this range (current schema uses
/// i64 row ids starting at 1), so this gives ample headroom for
/// disambiguating players vs enemies by id alone on the client.
pub const ENEMY_ID_BASE: EntityId = 1_000_000_000;
/// First entity id reserved for server-spawned loot bags. Above the enemy
/// partition so the client can route a Position / EntityDespawn by id
/// alone: < ENEMY_ID_BASE → player, < LOOT_BAG_ID_BASE → enemy,
/// < PET_ID_BASE → bag, else pet.
pub const LOOT_BAG_ID_BASE: EntityId = 2_000_000_000;
/// First entity id reserved for server-spawned player-owned pets
/// (Track 11). Sits above the bag partition; the five ranges
/// (player < 1B, enemy < 2B, bag < 3B, pet < 4B, vehicle ≥ 4B) cover the
/// id space the client routes on.
pub const PET_ID_BASE: EntityId = 3_000_000_000;
/// First entity id reserved for vehicles (PD_W0036). The pet range ends
/// here: a pet id is never minted at or above it, on either side, or a
/// client would make a pet of every vehicle.
pub const VEHICLE_ID_BASE: EntityId = 4_000_000_000;

/// What an entity id names. The id space is partitioned (the `*_ID_BASE`
/// constants above), so an id's kind is its range and nothing else; ask this
/// instead of comparing against the bases, so the partitions are written down
/// once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    /// A player: the id is the character's row id.
    Player,
    /// A server-spawned mob (a charmed mob is re-keyed as a pet).
    Enemy,
    /// A loot bag or a corpse: corpses mint their ids from the bag range.
    Bag,
    /// A player-owned pet, summoned or charmed.
    Pet,
    /// A vehicle: something with seats that carries players.
    Vehicle,
}

impl IdKind {
    pub fn of(id: EntityId) -> Self {
        if id < ENEMY_ID_BASE {
            Self::Player
        } else if id < LOOT_BAG_ID_BASE {
            Self::Enemy
        } else if id < PET_ID_BASE {
            Self::Bag
        } else if id < VEHICLE_ID_BASE {
            Self::Pet
        } else {
            Self::Vehicle
        }
    }
}

/// Track 12 Piece A — pet command codes. Wire format: a single u8
/// on `ClientWorldMsg::PetCommand.command`. Values reserved for
/// future commands (Follow/Guard/Sit) are present so the server can
/// add behaviour without a protocol bump; for now they're no-ops.
pub mod pet_command {
    pub const FOLLOW: u8 = 0;
    pub const GUARD: u8 = 1;
    pub const ATTACK: u8 = 2;
    pub const BACK: u8 = 3;
    pub const SIT: u8 = 4;
}

#[cfg(test)]
mod id_kind_tests {
    use super::{IdKind, ENEMY_ID_BASE, LOOT_BAG_ID_BASE, PET_ID_BASE, VEHICLE_ID_BASE};

    #[test]
    fn each_partition_starts_at_its_base() {
        assert_eq!(IdKind::of(1), IdKind::Player);
        assert_eq!(IdKind::of(ENEMY_ID_BASE - 1), IdKind::Player);
        assert_eq!(IdKind::of(ENEMY_ID_BASE), IdKind::Enemy);
        assert_eq!(IdKind::of(LOOT_BAG_ID_BASE - 1), IdKind::Enemy);
        assert_eq!(IdKind::of(LOOT_BAG_ID_BASE), IdKind::Bag);
        assert_eq!(IdKind::of(PET_ID_BASE - 1), IdKind::Bag);
        assert_eq!(IdKind::of(PET_ID_BASE), IdKind::Pet);
        // The pet range is closed: a vehicle is never read as a pet.
        assert_eq!(IdKind::of(VEHICLE_ID_BASE - 1), IdKind::Pet);
        assert_eq!(IdKind::of(VEHICLE_ID_BASE), IdKind::Vehicle);
        assert_eq!(IdKind::of(u64::MAX), IdKind::Vehicle);
    }
}

#[cfg(test)]
mod coins_tests {
    use super::Coins;

    #[test]
    fn total_and_from_copper_roundtrip() {
        let c = Coins::from_copper(1_234_567);
        assert_eq!(
            c,
            Coins {
                platinum: 1,
                gold: 23,
                silver: 45,
                copper: 67
            }
        );
        assert_eq!(c.total_copper(), 1_234_567);
        assert_eq!(Coins::from_copper(-5), Coins::ZERO);
    }

    #[test]
    fn spend_exact_from_copper() {
        let mut c = Coins {
            copper: 100,
            ..Coins::ZERO
        };
        assert!(c.spend(36));
        assert_eq!(
            c,
            Coins {
                copper: 64,
                ..Coins::ZERO
            }
        );
    }

    #[test]
    fn spend_leaves_a_copper_hoard_intact() {
        // The whole point of independent stacks: buying a 1c candle out of a
        // 5000-copper hoard must NOT silently consolidate it into silver.
        let mut c = Coins {
            copper: 5000,
            ..Coins::ZERO
        };
        assert!(c.spend(1));
        assert_eq!(
            c,
            Coins {
                copper: 4999,
                ..Coins::ZERO
            }
        );
    }

    #[test]
    fn spend_breaks_a_higher_coin_into_change() {
        // Pay 1 copper out of a lone platinum → 0p 99g 99s 99c (= 999_999c).
        let mut c = Coins {
            platinum: 1,
            ..Coins::ZERO
        };
        assert!(c.spend(1));
        assert_eq!(
            c,
            Coins {
                platinum: 0,
                gold: 99,
                silver: 99,
                copper: 99
            }
        );
        assert_eq!(c.total_copper(), 999_999);
    }

    #[test]
    fn spend_rejects_when_unaffordable_and_leaves_wallet_untouched() {
        let mut c = Coins {
            silver: 1,
            ..Coins::ZERO
        };
        assert!(!c.spend(150));
        assert_eq!(
            c,
            Coins {
                silver: 1,
                ..Coins::ZERO
            }
        );
    }

    #[test]
    fn add_payout_reduces_payout_but_not_existing_stacks() {
        // Existing 99 raw copper stays raw; the 5000c payout arrives as 50s.
        let mut c = Coins {
            copper: 99,
            ..Coins::ZERO
        };
        c.add_payout(5000);
        assert_eq!(
            c,
            Coins {
                platinum: 0,
                gold: 0,
                silver: 50,
                copper: 99
            }
        );
        assert_eq!(c.total_copper(), 5099);
    }

    // ── Banker slice 1: tier exchange + deposit/withdraw math ──

    #[test]
    fn exchange_up_converts_whole_multiples_and_preserves_value() {
        // 200 copper → 2 silver; the rest of the wallet is untouched.
        let mut c = Coins {
            copper: 250,
            gold: 1,
            ..Coins::ZERO
        };
        let before = c.total_copper();
        assert!(c.exchange(0, 1, 200).is_ok());
        assert_eq!(
            c,
            Coins {
                copper: 50,
                silver: 2,
                gold: 1,
                ..Coins::ZERO
            }
        );
        assert_eq!(c.total_copper(), before, "0% fee preserves value");
    }

    #[test]
    fn exchange_up_partial_converts_and_keeps_remainder() {
        // 150 copper -> 1 silver, with the unconvertible 50 copper left in place.
        let mut c = Coins {
            copper: 150,
            ..Coins::ZERO
        };
        let before = c.total_copper();
        assert!(c.exchange(0, 1, 150).is_ok());
        assert_eq!(
            c,
            Coins {
                copper: 50,
                silver: 1,
                ..Coins::ZERO
            }
        );
        assert_eq!(c.total_copper(), before, "0% fee preserves value");
    }

    #[test]
    fn exchange_up_rejects_below_one_target_coin() {
        // 50 copper can't make even one silver — nothing converts.
        let mut c = Coins {
            copper: 50,
            ..Coins::ZERO
        };
        assert!(c.exchange(0, 1, 50).is_err());
        assert_eq!(
            c,
            Coins {
                copper: 50,
                ..Coins::ZERO
            }
        );
    }

    #[test]
    fn exchange_down_always_divides_evenly() {
        let mut c = Coins {
            silver: 1,
            ..Coins::ZERO
        };
        assert!(c.exchange(1, 0, 1).is_ok());
        assert_eq!(
            c,
            Coins {
                copper: 100,
                ..Coins::ZERO
            }
        );
    }

    #[test]
    fn exchange_rejects_insufficient_same_tier_and_zero() {
        let mut c = Coins {
            copper: 100,
            ..Coins::ZERO
        };
        assert!(c.exchange(0, 1, 200).is_err(), "not enough copper");
        assert!(c.exchange(1, 1, 1).is_err(), "same tier");
        assert!(c.exchange(0, 1, 0).is_err(), "zero qty");
        assert_eq!(
            c,
            Coins {
                copper: 100,
                ..Coins::ZERO
            },
            "no partial mutation"
        );
    }

    #[test]
    fn deposit_helpers_are_per_tier() {
        let wallet = Coins {
            silver: 5,
            copper: 30,
            ..Coins::ZERO
        };
        let amt = Coins {
            silver: 2,
            copper: 30,
            ..Coins::ZERO
        };
        assert!(wallet.has_at_least(amt));
        assert!(!wallet.has_at_least(Coins {
            silver: 6,
            ..Coins::ZERO
        }));
        assert_eq!(
            wallet.sub_each(amt),
            Coins {
                silver: 3,
                ..Coins::ZERO
            }
        );
        assert_eq!(Coins::ZERO.add_each(amt), amt);
    }

    #[test]
    fn a_coin_amount_refuses_any_negative_tier() {
        use super::{CoinAmount, NegativeCoins};
        let fine = Coins {
            platinum: 1,
            gold: 0,
            silver: 3,
            copper: 0,
        };
        assert_eq!(CoinAmount::try_from(fine).map(CoinAmount::get), Ok(fine));
        assert_eq!(CoinAmount::try_from(Coins::ZERO), Ok(CoinAmount::ZERO));
        for bad in [
            Coins {
                platinum: -1,
                ..Coins::ZERO
            },
            Coins {
                gold: -1,
                ..Coins::ZERO
            },
            Coins {
                silver: -1,
                ..Coins::ZERO
            },
            Coins {
                copper: i64::MIN,
                platinum: 5,
                ..Coins::ZERO
            },
        ] {
            assert_eq!(CoinAmount::try_from(bad), Err(NegativeCoins), "{bad:?}");
        }
    }

    #[test]
    fn has_negative_flags_malformed_amounts() {
        assert!(Coins {
            copper: -1,
            ..Coins::ZERO
        }
        .has_negative());
        assert!(!Coins {
            copper: 1,
            ..Coins::ZERO
        }
        .has_negative());
    }
}

#[cfg(test)]
mod coin_breaking_tests {
    use super::Coins;

    fn c(p: i64, g: i64, s: i64, cu: i64) -> Coins {
        Coins {
            platinum: p,
            gold: g,
            silver: s,
            copper: cu,
        }
    }

    /// The case the tester raised: 10 gold, pay 5 silver, expect 9g 95s.
    #[test]
    fn paying_silver_breaks_one_gold() {
        let mut purse = c(0, 10, 0, 0);
        assert!(purse.pay_value_of(c(0, 0, 5, 0)));
        assert_eq!(purse, c(0, 9, 95, 0));
    }

    /// Breaking cascades a tier at a time, so change comes back as coins of the
    /// next tier rather than a heap of copper.
    #[test]
    fn paying_copper_from_gold_cascades_one_tier_at_a_time() {
        let mut purse = c(0, 10, 0, 0);
        assert!(purse.pay_value_of(c(0, 0, 0, 5)));
        assert_eq!(purse, c(0, 9, 99, 95));
    }

    /// Nothing is invented: the total is identical before and after.
    #[test]
    fn breaking_conserves_total_value() {
        let mut purse = c(1, 5, 5, 75);
        let before = purse.total_copper();
        let want = c(0, 0, 6, 0);
        assert!(purse.pay_value_of(want));
        assert_eq!(purse.total_copper() + want.total_copper(), before);
    }

    /// A purse of silver CAN pay a gold. Money is money: what matters is
    /// whether the purse is worth enough, not which coins it happens to hold.
    /// Refusing this was the original complaint.
    #[test]
    fn silver_can_pay_a_gold() {
        let mut purse = c(0, 0, 100, 0);
        assert!(purse.pay_value_of(c(0, 1, 0, 0)));
        assert_eq!(purse, Coins::ZERO, "100 silver is exactly one gold");
    }

    /// Paying upward takes only what is needed and leaves the rest alone.
    #[test]
    fn paying_a_gold_from_mixed_silver_leaves_the_remainder() {
        let mut purse = c(0, 0, 150, 0);
        assert!(purse.pay_value_of(c(0, 1, 0, 0)));
        assert_eq!(purse, c(0, 0, 50, 0));
    }

    /// A purse that simply does not hold enough is still refused, untouched.
    #[test]
    fn insufficient_total_is_refused_without_mutating() {
        let mut purse = c(0, 0, 3, 0);
        assert!(!purse.pay_value_of(c(0, 0, 5, 0)));
        assert_eq!(purse, c(0, 0, 3, 0));
    }

    /// An exact per-tier payment behaves exactly as sub_each did, so the common
    /// case is unchanged.
    #[test]
    fn exact_payment_needs_no_breaking() {
        let mut purse = c(1, 2, 3, 4);
        assert!(purse.pay_value_of(c(1, 2, 3, 4)));
        assert_eq!(purse, Coins::ZERO);
    }

    /// Platinum breaks down through gold when silver is short.
    #[test]
    fn breaking_reaches_across_multiple_tiers() {
        let mut purse = c(1, 0, 0, 0);
        assert!(purse.pay_value_of(c(0, 0, 1, 0)));
        assert_eq!(purse, c(0, 99, 99, 0));
        assert_eq!(purse.total_copper(), 1_000_000 - 100);
    }
}

/// Property tests for the coin arithmetic: whatever the purse and the request,
/// value is never created or destroyed and no tier goes negative. Coin is the
/// thing a dupe or a rounding bug would make, so these search the space rather
/// than check a handful of examples.
#[cfg(test)]
mod coin_properties {
    use super::Coins;
    use proptest::prelude::*;

    /// Ordinary purses most of the time, and enormous ones too: up to a
    /// trillion platinum (10^18 copper, below i64's 9.2 x 10^18), where the
    /// arithmetic's products are largest. Saturation itself (past 9.2 x 10^12
    /// platinum) is out of reach of any economy and not generated.
    fn purse() -> impl Strategy<Value = Coins> {
        let tier = |max: i64| prop_oneof![3 => 0i64..1_000_000, 1 => 0i64..max];
        (
            tier(1_000_000_000_000_000),
            tier(1_000_000_000_000_000),
            tier(1_000_000_000_000),
            tier(1_000_000_000_000),
        )
            .prop_map(|(copper, silver, gold, platinum)| Coins {
                copper,
                silver,
                gold,
                platinum,
            })
    }

    fn no_negative_tier(c: Coins) -> bool {
        !c.has_negative()
    }

    proptest! {
        /// An exchange keeps the purse's total value, or refuses and leaves it as it was.
        #[test]
        fn an_exchange_never_changes_the_total(mut p in purse(), from in 0u8..5, to in 0u8..5, qty in 0u32..2_000_000) {
            let before = p;
            match p.exchange(from, to, qty) {
                Ok(()) => {
                    prop_assert_eq!(p.total_copper(), before.total_copper());
                    prop_assert!(no_negative_tier(p));
                }
                Err(_) => prop_assert_eq!(p, before),
            }
        }

        /// A spend takes exactly its cost, or refuses and takes nothing.
        #[test]
        fn a_spend_takes_exactly_its_cost(mut p in purse(), cost in -10i64..2_000_000_000) {
            let before = p;
            if p.spend(cost) {
                prop_assert_eq!(p.total_copper(), before.total_copper() - cost);
                prop_assert!(no_negative_tier(p));
            } else {
                prop_assert_eq!(p, before);
                prop_assert!(cost < 0 || before.total_copper() < cost);
            }
        }

        /// Paying the value of some coins takes exactly that value, or nothing.
        #[test]
        fn paying_a_value_takes_exactly_that_value(mut p in purse(), want in purse()) {
            let before = p;
            if p.pay_value_of(want) {
                prop_assert_eq!(p.total_copper(), before.total_copper() - want.total_copper());
                prop_assert!(no_negative_tier(p));
            } else {
                prop_assert_eq!(p, before);
            }
        }

        /// A payout adds exactly its amount.
        #[test]
        fn a_payout_adds_exactly_its_amount(mut p in purse(), amount in 0i64..1_000_000_000) {
            let before = p.total_copper();
            p.add_payout(amount);
            prop_assert_eq!(p.total_copper(), before + amount);
            prop_assert!(no_negative_tier(p));
        }
    }
}
