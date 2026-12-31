//! The world loop's state: `WorldState`, everything that lives across ticks, and
//! `Intents`, the queues one tick's message drain fills and its later steps
//! apply (with the intent types they hold). Moved out of `tick::run` as the first
//! step of splitting it into phases; each phase destructures these back into the
//! same local names the code always used.

use super::*;

/// Cast lifecycle event collected during message dispatch, fanned out
/// after the dispatch loop in a single sweep so we don't need to re-fetch
/// `connections` for each one.
pub(super) enum CastEvent {
    Start { spell_name: String, duration: f32 },
    Complete { spell_name: String },
    Fail { reason: String },
}

/// Track 6 sub-task 2 — buffered attack intent. Decoded by the handler;
/// the post-dispatch sweep below runs `combat::calc_swing` (server
/// authority on damage roll) and applies the resulting damage to the
/// target — both enemies and (sub-task 3) players.
pub(super) struct AttackIntent {
    pub(super) attacker: u64,
    pub(super) target_id: protocol::world::EntityId,
    // The wire `weapon_path` is intentionally dropped here: the resolver derives
    // the weapon from the server's equipment map, not the client's claim (Phase 1
    // exploit gate, finding 5). `is_offhand` is kept — it selects the equip slot
    // (0 main / 1 off) and applies the off-hand damage penalty.
    pub(super) is_offhand: bool,
    pub(super) dmg_type: protocol::world::DamageType,
    /// `Some` when this swing is an active skill's (client-authority audit
    /// item 6): the ordinary main-hand roll times the skill's multiplier,
    /// outside the auto-attack swing-rate limiter (the skill's own cooldown
    /// paces it), with the skill's effect on a landed hit. The stamina and
    /// the cooldown were charged when the intent was resolved.
    pub(super) skill: Option<SkillSwing>,
}

/// The part of an active skill that rides a swing.
pub(super) struct SkillSwing {
    pub(super) mult: f32,
    pub(super) effect: active_skills::Effect,
    pub(super) stun_duration: f32,
}

/// A `UseSkill` the handler accepted, resolved in step 4g: the target
/// checked, the stamina and cooldown charged, then a SELF effect applied or
/// a skill swing queued for step 4h.
pub(super) struct UseSkillIntent {
    pub(super) user: u64,
    pub(super) skill_name: String,
    pub(super) target_id: Option<protocol::world::EntityId>,
}

/// A character whose logout save did not fully land, and when it was queued.
pub(super) struct PendingSave {
    pub(super) conn: PerConnection,
    pub(super) since: Instant,
}

pub(super) struct CastSpellIntent {
    pub(super) caster: u64,
    pub(super) spell_name: String,
    pub(super) target_id: Option<protocol::world::EntityId>,
    pub(super) cast_name_at_dispatch: String,
    pub(super) cast_set_at_at_dispatch: Option<Instant>,
    /// Track 17.2 — caster pos at CastStart, for the movement gate.
    pub(super) cast_start_pos_at_dispatch: Vec3f,
}

/// Track 5 sub-task 4 — buffered loot pickup intent. `Slot(None)` is
/// the "take everything" variant; `Slot(Some(idx))` is the
/// "take one specific slot" variant. Same buffering rationale as
/// AttackIntent.
pub(super) struct LootIntent {
    pub(super) looter: u64,
    pub(super) bag_id: protocol::world::EntityId,
    pub(super) slot: Option<u32>,
}

/// Track 4 sub-task 4 combat event. Same shape as CastEvent — one-shot
/// per arrival, not coalesced, ordered.
pub(super) enum CombatEvent {
    Hit {
        target: u64,
        amount: i32,
        crit: bool,
        dmg_type: protocol::world::DamageType,
    },
    Miss {
        target: u64,
    },
    Evade {
        target: u64,
    },
}

/// Everything the world loop keeps from one tick to the next.
pub(super) struct WorldState {
    pub(super) cfg: Arc<Config>,
    pub(super) pool: SqlitePool,
    pub(super) server: RenetServer,
    pub(super) connections: HashMap<ClientId, PerConnection>,
    /// Logins that were refused and are not gone yet (`session::turn_away`).
    /// None of them is in `connections`; one may share its id with a body that
    /// is (the same character, lingering after a dropped link), so nothing it
    /// sends is read and nothing about its going touches that body.
    pub(super) turned_away: HashMap<ClientId, super::session::TurnedAway>,
    /// When each account last came to the world's door, for as long as it may
    /// not come again (`world::LOGINS_APART`).
    pub(super) logins: HashMap<i64, Instant>,
    pub(super) aoi: AoiGrid,
    pub(super) last_checkpoint: Instant,
    pub(super) pending_saves: Vec<PendingSave>,
    pub(super) last_pending_retry: Instant,
    pub(super) enemy_pos_sent: u64,
    pub(super) last_fan_report: Instant,
    pub(super) tick_health: crate::world::health::TickHealth,
    pub(super) last_health_report: Instant,
    pub(super) last_ban_sweep: Instant,
    pub(super) last_ledger_sweep: Option<Instant>,
    pub(super) last_time_broadcast: Instant,
    pub(super) ban_tx: tokio::sync::mpsc::UnboundedSender<Vec<i64>>,
    pub(super) ban_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<i64>>,
    pub(super) ban_sweep_in_flight: bool,
    pub(super) spawner: Spawner,
    pub(super) enemies: HashMap<EntityId, Entity>,
    pub(super) loot_bags: HashMap<EntityId, LootBag>,
    pub(super) group_manager: GroupManager,
    pub(super) trade_manager: crate::world::trade::TradeManager,
    pub(super) corpses: HashMap<EntityId, crate::world::corpses::Corpse>,
    /// The ground (world/terrain.rs): what every body stands on and every
    /// sight line is checked against.
    /// What stands on it rides with it (`Terrain::obstacles`,
    /// world/obstacles.rs): what stops a body and blocks a line of sight.
    pub(super) terrain: std::sync::Arc<crate::world::terrain::Terrain>,
    /// Where a wandering animal may stand (world/roam_map.rs): the floors
    /// reachable from the town without crossing a face.
    pub(super) roam_map: std::sync::Arc<crate::world::roam_map::RoamMap>,
    /// The air each departed character left with (tick/breath.rs): leaving
    /// is no way to a fresh breath.
    pub(super) air_ledger: super::breath::AirLedger,
    /// The vehicles in the world (tick/vehicles.rs; the client repo's
    /// docs/design/vehicles.md). Not in the AOI grid: each carries its cell,
    /// and there is at most one per player.
    pub(super) vehicles: HashMap<EntityId, crate::world::vehicles::Vehicle>,
    /// Since when each open door has stood open (tick/doors.rs). Which are
    /// open the obstacles know themselves (`Obstacles::is_open`).
    pub(super) open_since: HashMap<u16, Instant>,
    /// What each departed character still had on cooldown
    /// (tick/cooldown_ledger.rs): leaving is no way to a fresh set.
    pub(super) cooldown_ledger: super::cooldown_ledger::CooldownLedger,
    /// What each account that has just left may not have afresh
    /// (tick/account_ledger.rs).
    pub(super) account_ledger: super::account_ledger::AccountLedger,
}

// Track 6 sub-task 5 — group intents buffered for the
// post-dispatch sweep. The sweep needs the full connections
// map (to resolve names to ids + fan rosters to multiple
// members), so we can't process inline in handle_message.
pub(super) struct GroupInviteI {
    pub(super) inviter: u64,
    pub(super) target_name: String,
}

pub(super) struct GroupAcceptI {
    pub(super) invitee: u64,
    pub(super) from: u64,
}

pub(super) struct GroupLeaveI {
    pub(super) member: u64,
}

pub(super) struct GroupKickI {
    pub(super) leader: u64,
    pub(super) target_name: String,
}

pub(super) struct GroupLootModeI {
    pub(super) leader: u64,
    pub(super) mode: u8,
}

pub(super) struct GroupPassLeadershipI {
    pub(super) leader: u64,
    pub(super) new_leader: u64,
}

pub(super) struct AutosplitNoticeI {
    pub(super) char_id: u64,
    pub(super) on: bool,
}

// PD_W0024 — quest accept / abandon lifecycle intents in ONE
// arrival-order queue (not bucketed per-type), so a same-tick
// abandon-then-accept (or accept-then-abandon) on the same quest
// resolves to the client's LAST-stated intent instead of a per-type
// drain order. The drain only mutates in-memory `active_quests` +
// marks `quests_dirty`; the end-of-tick flush (step 6-ter) does the
// single reconciling DB write, so a forged storm can't amplify into an
// awaited write per message.
pub(super) enum QuestLifecycle {
    Accept,
    Abandon,
}

// Track 12 Piece A — pet commands. Buffered to apply after
// message dispatch so we can mutate `enemies` (where pets
// live) without overlapping the handler's mutable
// `connections` borrow.
pub(super) struct PetCommandI {
    pub(super) owner: u64,
    pub(super) command: u8,
    pub(super) target_id: Option<EntityId>,
}

// Track 13.2 — move-item intents. Buffered like pet commands;
// dispatch runs after the message-drain so we don't overlap
// the handler's mut borrow on `conn`.
pub(super) struct MoveItemI {
    pub(super) owner: u64,
    pub(super) src_location: String,
    pub(super) src_slot: u32,
    pub(super) dst_location: String,
    pub(super) dst_slot: u32,
}

// PD_W0028 — trade intents, buffered like everything else.
pub(super) enum TradeI {
    Request {
        requester: u64,
        target: u64,
    },
    OfferItem {
        owner: u64,
        window_slot: u8,
        from_location: String,
        from_slot: u32,
    },
    RetrieveItem {
        owner: u64,
        window_slot: u8,
    },
    OfferCoins {
        owner: u64,
        coins: protocol::world::CoinAmount,
    },
    Accept {
        owner: u64,
    },
    Cancel {
        owner: u64,
    },
}

// Track 13.2.b — split + drop intents.
pub(super) struct SplitStackI {
    pub(super) owner: u64,
    pub(super) src_location: String,
    pub(super) src_slot: u32,
    pub(super) dst_location: String,
    pub(super) dst_slot: u32,
    pub(super) count: u32,
}

pub(super) struct DropItemI {
    pub(super) owner: u64,
    pub(super) location: String,
    pub(super) slot: u32,
    pub(super) count: u32,
}

// Track 15.1 — destroy intents (no loot bag).
pub(super) struct DestroyItemI {
    pub(super) owner: u64,
    pub(super) location: String,
    pub(super) slot: u32,
    pub(super) count: u32,
}

// Track 15.2 — use-consumable intents.
pub(super) struct UseConsumableI {
    pub(super) owner: u64,
    pub(super) location: String,
    pub(super) slot: u32,
}

// Track 15.2 follow-up — GM /give intents (server-side spawn).
pub(super) struct GmGiveI {
    pub(super) owner: u64,
    pub(super) item_name: String,
    pub(super) qty: u32,
}

// Track 13.3 — equip / unequip intents.
pub(super) struct EquipItemI {
    pub(super) owner: u64,
    pub(super) src_location: String,
    pub(super) src_slot: u32,
    pub(super) equip_slot: u8,
}

pub(super) struct UnequipItemI {
    pub(super) owner: u64,
    pub(super) equip_slot: u8,
    pub(super) dst_location: String,
    pub(super) dst_slot: u32,
}

pub(super) struct BuyItemI {
    pub(super) owner: u64,
    #[allow(dead_code)] // vendor stock validation lands once server NPCs do
    pub(super) vendor_id: EntityId,
    pub(super) item_name: String,
    pub(super) qty: u32,
}

pub(super) struct SellItemI {
    pub(super) owner: u64,
    pub(super) slot: protocol::world::SlotRef,
    pub(super) qty: u32,
}

// PD_W0015 — Banker, slice 1 (coins): deposit / withdraw / exchange.
pub(super) struct BankDepositI {
    pub(super) owner: u64,
    pub(super) coins: protocol::world::CoinAmount,
}

pub(super) struct BankWithdrawI {
    pub(super) owner: u64,
    pub(super) coins: protocol::world::CoinAmount,
}

pub(super) struct BankExchangeI {
    pub(super) owner: u64,
    pub(super) from_tier: u8,
    pub(super) to_tier: u8,
    pub(super) qty: u32,
}

// PD_W0016 — Banker, slice 2 (item vaults): store / withdraw whole stacks.
pub(super) struct BankStoreItemI {
    pub(super) owner: u64,
    pub(super) src_location: String,
    pub(super) src_slot: u32,
    pub(super) shared: bool,
}

pub(super) struct BankWithdrawItemI {
    pub(super) owner: u64,
    pub(super) shared: bool,
    pub(super) vault_slot: u32,
    pub(super) inner_slot: Option<u32>,
}

// PD_W0032 — the vault in the cursor grammar: one click on a vault cell.
pub(super) struct BankMoveItemI {
    pub(super) owner: u64,
    pub(super) shared: bool,
    pub(super) vault_slot: u32,
    pub(super) inner_slot: Option<u32>,
    pub(super) to_cursor: bool,
}

/// A vehicle request (`tick/vehicles.rs`): a deed used (its vehicle summoned
/// or put away), a seat asked for, or a seat left.
pub(in crate::world) enum VehicleRequest {
    UseDeed {
        cid: ClientId,
        item: &'static crate::world::items::Item,
    },
    Board {
        cid: ClientId,
        vehicle: EntityId,
        seat: u8,
    },
    Disembark {
        cid: ClientId,
    },
}

/// Where a character is bound: the zone, and the place in it.
pub(super) type BoundAt = (Option<String>, (f32, f32, f32));

/// One tick's queues, filled by the message drain (step 3) and emptied by the
/// steps that apply them.
#[derive(Default)]
pub(super) struct Intents {
    pub(super) to_disconnect: Vec<ClientId>,
    // Clients whose message handling panicked this tick (`intake`), their
    // batch undone, dropped as cut connections straight after the drain
    // (`session::drop_panicked`).
    pub(super) panicked: Vec<ClientId>,
    pub(super) newly_in_world: Vec<ClientId>,
    // Cast lifecycle events from this tick. Stored verbatim and fanned
    // out in order — coalescing CastStart + CastComplete from the same
    // sender would silently drop a fast-cast complete.
    pub(super) cast_fanouts: Vec<(ClientId, CastEvent)>,
    // Track 4 sub-task 4 combat events. Verbatim queue (Hit/Miss/Evade
    // are one-shot visuals, ordered).
    pub(super) combat_fanouts: Vec<(ClientId, CombatEvent)>,
    // Track 4 sub-task 5 — dying clients to fan out as EntityDied.
    // Dedup-on-insert in case the dying client somehow sends Death
    // twice in one tick.
    pub(super) death_fanouts: Vec<ClientId>,
    // Track 22.H — player target broadcasts queued for the
    // post-dispatch fan-out (which needs the in_world recipients
    // list, not available inside the per-message dispatch).
    pub(super) player_target_fanouts: Vec<(ClientId, Option<EntityId>)>,
    // Chat fan-out queue. Each entry carries the sender's client id
    // so the drain step can exclude the sender from broadcast
    // recipients and resolve the sender's connection for Tell
    // bounce-backs when the target name doesn't match.
    pub(super) chat_fanouts: Vec<(
        ClientId,
        protocol::world::ChatChannel,
        String,
        String,
        Option<String>,
    )>,
    // Player-inspect requests. `(inspector_client_id, target_char_id)`.
    pub(super) inspect_intents: Vec<(ClientId, i64)>,
    // Track 5 sub-task 3 — player → server attack intents queued for
    // the apply phase after dispatch. Verbatim queue (each swing is
    // a distinct event; coalescing would silently drop multi-hit
    // combos).
    pub(super) attack_intents: Vec<AttackIntent>,
    pub(super) use_skill_intents: Vec<UseSkillIntent>,
    pub(super) cast_spell_intents: Vec<CastSpellIntent>,
    // Casters already told this tick that an extra CastSpell was dropped.
    pub(super) cast_overflow_told: Vec<ClientId>,
    pub(super) group_invite_intents: Vec<GroupInviteI>,
    pub(super) group_accept_intents: Vec<GroupAcceptI>,
    pub(super) group_leave_intents: Vec<GroupLeaveI>,
    pub(super) group_kick_intents: Vec<GroupKickI>,
    pub(super) group_loot_mode_intents: Vec<GroupLootModeI>,
    pub(super) group_pass_leadership_intents: Vec<GroupPassLeadershipI>,
    pub(super) autosplit_notice_intents: Vec<AutosplitNoticeI>,
    // Track 5 sub-task 4 — player → server loot pickup intents.
    // Verbatim queue; sub-task 4 is FFA loot so order matters for
    // contested bags (first arrival wins the slot).
    pub(super) loot_intents: Vec<LootIntent>,
    // PD_W0027 — ground pickups to the cursor slot: (looter, bag_id).
    pub(super) loot_to_cursor_intents: Vec<(u64, u64)>,
    // Corpse / resurrection Slice 3 — (responder, corpse_id, accept) responses
    // to a res offer, applied after dispatch where the corpses map is in scope.
    pub(super) resurrect_accept_intents: Vec<(u64, protocol::world::EntityId, bool)>,
    // Where each character who was bound this tick is bound now, written the
    // same tick (see db::set_bind_point).
    pub(super) bind_intents: HashMap<i64, BoundAt>,
    // PD_W0023 — dev-gated Test Panel spawns, applied alongside the natural
    // spawner pass where the enemies map + AOI grid are in scope.
    pub(super) dev_spawn_intents: Vec<(
        crate::world::connection::Vec3f,
        crate::world::zones::MobTemplate,
    )>,
    // The Test Panel's "Despawn All Enemies": the GM and their position,
    // applied with the dev spawns.
    pub(super) dev_despawn_intents: Vec<(ClientId, Vec3f)>,
    // GM flight: the GMs who took to the air this tick (the flight itself is
    // set in the drain). Every mob forgets them where the enemies map is.
    pub(super) fly_takeoffs: Vec<ClientId>,
    // Vehicles: a deed used, a seat asked for or left, applied after the
    // consumables where the enemies map is (`vehicles.rs`).
    pub(super) vehicle_requests: Vec<VehicleRequest>,
    // Each spell bar that changed this tick (a memorize, a forget, the
    // one-time seed) as it was left, written after dispatch where the pool is:
    // its gems, and whether the server holds the character's bar.
    pub(super) spell_gem_saves: HashMap<i64, (Vec<(i32, String)>, bool)>,
    // PD_W0023 — quest turn-ins (responder, quest_id), applied after dispatch
    // where the DB pool is in scope (the completion persists before the award).
    pub(super) complete_quest_intents: Vec<(u64, String)>,
    pub(super) quest_lifecycle_intents: Vec<(u64, QuestLifecycle, String)>,
    pub(super) consider_intents: Vec<(ClientId, EntityId)>,
    pub(super) pet_command_intents: Vec<PetCommandI>,
    pub(super) move_item_intents: Vec<MoveItemI>,
    pub(super) trade_intents: Vec<TradeI>,
    pub(super) split_stack_intents: Vec<SplitStackI>,
    pub(super) drop_item_intents: Vec<DropItemI>,
    pub(super) destroy_item_intents: Vec<DestroyItemI>,
    pub(super) use_consumable_intents: Vec<UseConsumableI>,
    pub(super) gm_give_intents: Vec<GmGiveI>,
    pub(super) equip_item_intents: Vec<EquipItemI>,
    pub(super) unequip_item_intents: Vec<UnequipItemI>,
    pub(super) buy_item_intents: Vec<BuyItemI>,
    pub(super) sell_item_intents: Vec<SellItemI>,
    pub(super) bank_deposit_intents: Vec<BankDepositI>,
    pub(super) bank_withdraw_intents: Vec<BankWithdrawI>,
    pub(super) bank_exchange_intents: Vec<BankExchangeI>,
    pub(super) bank_store_item_intents: Vec<BankStoreItemI>,
    pub(super) bank_withdraw_item_intents: Vec<BankWithdrawItemI>,
    pub(super) bank_move_item_intents: Vec<BankMoveItemI>,
    // PD_W0035 — doors worked this tick (tick/doors.rs): who, which, and
    // whether it is to stand open; and the ones creatures are held at.
    pub(super) use_door_intents: Vec<(ClientId, u16, bool)>,
    pub(super) mob_door_intents: Vec<u16>,
    // EQ's eating emote for the people near anyone who eats or drinks this tick
    // (by hand in the consumable step, on their own at the regen step), fanned
    // once both steps have run.
    pub(super) eat_emotes: Vec<(ClientId, String)>,
}
