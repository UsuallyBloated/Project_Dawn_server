//! Server-authoritative enemy entity. Owns its position, HP, AI state,
//! and aggro table. The tick loop holds these in
//! `HashMap<EntityId, Entity>` keyed by the server-minted enemy id
//! (partition starts at `protocol::world::ENEMY_ID_BASE`).
//!
//! The state machine mirrors the GDScript `enemy.gd` semantics —
//! Idle / Chase / Attack / Leash / Dead, plus the timers that gate
//! transitions — but with no Godot dependency. Client-side `enemy.gd`
//! remains the legacy single-player Test Room implementation; the
//! launcher-mode client will be a render-only consumer (sub-task 2).

use super::buffs::{ActiveBuff, BuffEffect};
use super::obstacles::{ShutDoors, Span, BODY_HEIGHT, BODY_RADIUS, FREE_SLACK, P2};
use super::roam::{self, Roam};
use super::roam_map::RoamMap;
use super::{connection::Vec3f, zones::MobTemplate};
use protocol::world::{EntityId, ENEMY_ID_BASE, PET_ID_BASE};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub(crate) mod assist;
pub(crate) mod route;
#[cfg(test)]
mod route_trial;
pub(crate) mod spread;

/// Below this much movement since the last Position send, a mob counts as
/// standing still: `step_toward`'s epsilon snap can nudge a stationary entity
/// by less, and a float compare would call that "moved" every tick.
const MOVED_EPSILON: f32 = 0.005;
/// Below this much turn since the last send, a mob counts as not having
/// turned. `face_toward` recomputes yaw from the same atan2 while its target
/// stands still, so this only has to absorb float noise.
const YAW_EPSILON: f32 = 0.001;
/// A mob in its attack strikes at a target within this many times its reach
/// (`melee_range`), and goes after them again past it: it enters its attack
/// at its reach and leaves it at this, so that it does not flap between the
/// two at the edge. (The client's `melee_range * 1.2`.)
const STRIKES_WITHIN: f32 = 1.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CcKind {
    Mez,
    Root,
    Snare {
        factor_pct: u8,
    }, // 0–100; 50 = half speed
    AttackSlow {
        factor_pct: u8,
    }, // extra delay fraction × 100
    /// Shield Bash (active skills, 2026-10-19): frozen like mez, but damage
    /// does not end it.
    Stun,
}

#[derive(Debug, Clone)]
pub struct ActiveCc {
    pub kind: CcKind,
    pub remaining: f32,
}

/// A damage-over-time spell on a mob or pet (spell batch step 5). Damage is
/// dealt in whole ticks of `dps x DOT_TICK_SECS`, the first one
/// `DOT_TICK_SECS` after it lands (the direct hit is the cast's own).
#[derive(Debug, Clone)]
pub struct ActiveDot {
    /// The spell's name: one DoT per name on a target, the newer replacing
    /// the older, so re-casting refreshes rather than stacks.
    pub name: String,
    /// Who gets the aggro, the threat and the kill credit.
    pub caster: EntityId,
    pub dps: f32,
    pub dmg_type: protocol::world::DamageType,
    pub remaining: f32,
    /// Seconds accumulated towards the next tick.
    pub tick_acc: f32,
    /// Whole ticks still to deal, set by `apply_dot` from the duration.
    /// The DoT lives until they are dealt, so float drift between
    /// `remaining` and `tick_acc` can never lose the last one.
    pub ticks_left: u32,
}

/// One DoT tick the AI sweep dealt, for the tick loop to fan and to credit.
#[derive(Debug, Clone)]
pub struct DotTick {
    pub name: String,
    pub caster: EntityId,
    pub amount: i32,
    pub dmg_type: protocol::world::DamageType,
}

impl ActiveCc {
    pub fn new_mez(duration: f32) -> Self {
        Self {
            kind: CcKind::Mez,
            remaining: duration,
        }
    }
    pub fn new_root(duration: f32) -> Self {
        Self {
            kind: CcKind::Root,
            remaining: duration,
        }
    }
    pub fn new_stun(duration: f32) -> Self {
        Self {
            kind: CcKind::Stun,
            remaining: duration,
        }
    }
    pub fn new_snare(slow_amount: f32, duration: f32) -> Self {
        let factor_pct = (slow_amount.clamp(0.0, 1.0) * 100.0) as u8;
        Self {
            kind: CcKind::Snare { factor_pct },
            remaining: duration,
        }
    }
    pub fn new_attack_slow(slow_amount: f32, duration: f32) -> Self {
        let factor_pct = (slow_amount.clamp(0.0, 1.0) * 100.0) as u8;
        Self {
            kind: CcKind::AttackSlow { factor_pct },
            remaining: duration,
        }
    }
}

/// Track 15.3 — pet stance. Only meaningful for pets (`owner.is_some()`);
/// non-pet enemies leave this at `Follow` (the default) and the
/// non-pet AI never reads it. `Follow` is legacy follow-the-owner-
/// and-inherit-target behaviour. `Guard` parks the pet at its current
/// position (no following, but still chases commanded / inherited
/// targets if attacked; the inheritance pre-pass in `tick/enemy_ai.rs` skips
/// auto-inheritance from owner attacks). `Sit` is full passive — pet
/// drops any current target, doesn't follow, doesn't aggro on
/// incoming damage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PetStance {
    #[default]
    Follow,
    Guard,
    Sit,
}

/// State machine for an `Entity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnemyState {
    /// Standing at spawn; scanning for aggro targets within `aggro_range`.
    Idle,
    /// Locked target; moving toward it. Transitions to `Attack` when in
    /// melee range, `Leash` when target leaves `leash_range`.
    Chase,
    /// In melee range of target; firing on `attack_interval`. Returns
    /// to `Chase` if target steps out.
    Attack,
    /// Returning to spawn after losing aggro. Heals on arrival.
    Leash,
    /// HP hit zero. Holds at the death position until the corpse linger
    /// expires, then `EntityDespawn` is broadcast and the entity is
    /// removed from the world map.
    Dead,
}

#[derive(Debug)]
pub struct Entity {
    pub id: EntityId,
    /// Index into the world's `spawn_points` vec. Used so the spawn
    /// point can be notified on death and start its respawn timer.
    pub spawn_point_idx: usize,
    /// Authored archetype data (display name, base stats, speeds). Cloned
    /// from the spawn point on instantiation so resists / overrides are
    /// per-entity if a future zone needs them.
    pub mob: MobTemplate,
    /// Spawn position (canonical, no jitter applied) — leash target.
    pub spawn_pos: Vec3f,
    pub pos: Vec3f,
    pub yaw: f32,
    pub hp: f32,
    pub max_hp: f32,

    pub state: EnemyState,
    /// Current aggro target. `None` outside Chase/Attack.
    pub target: Option<EntityId>,
    /// Aggro / credit table — what each attacker has taken off it
    /// (`hurt_by`), used for kill-credit XP routing on death
    /// (`tick/kills.rs::credited`). Pets contribute under
    /// their OWNER's id so XP routes to the owner naturally.
    pub aggro: HashMap<EntityId, f32>,
    /// Track 12 Piece A2 — per-actual-attacker threat table. Pets
    /// contribute under their own id here (not the owner's). Used
    /// only by the AI's `maybe_switch_target_by_threat` re-eval so
    /// the enemy can pull onto a pet that out-damages its current
    /// target by >= THREAT_SWITCH_MULT.
    pub threat: HashMap<EntityId, f32>,

    /// Time of last melee swing. Compared against
    /// `mob.attack_interval` to gate attack firing.
    pub last_attack_at: Option<Instant>,
    /// Time the entity entered its current state. Gates the corpse-
    /// linger window before EntityDespawn fires.
    pub state_entered_at: Instant,

    /// Monotonic sequence for Position broadcasts. Same role as
    /// `PerConnection.last_move_seq` — the client uses it to drop
    /// out-of-order updates on the unreliable channel.
    pub seq: u32,
    /// What the last Position fan-out carried, and when. The tick's
    /// `position_broadcast_due` compares against these so a mob standing
    /// still fans only the `ENEMY_POSITION_KEEPALIVE`, not every tick.
    /// `None` = never sent (the first tick after spawn always sends).
    pub last_bcast_pos: Vec3f,
    pub last_bcast_yaw: f32,
    pub last_bcast_at: Option<Instant>,

    /// Active crowd-control effects. Ticked every AI frame; empty is the
    /// common case (no per-tick allocation cost when idle).
    pub active_cc: Vec<ActiveCc>,
    /// Damage over time on this mob or pet (spell batch step 5): one entry
    /// per spell name, the newer cast replacing the older. Ticks every
    /// `DOT_TICK_SECS` in the AI sweep, builds aggro and threat for its
    /// caster, breaks mez, and kills with the same rewards as a direct hit.
    /// Cleared the moment the mob starts leashing home, and when its caster
    /// dies, ports or logs out, so nothing can be tagged and left to die
    /// from safety.
    pub active_dots: Vec<ActiveDot>,
    /// What was last told of the effects on this entity (its buffs, DoTs and
    /// CC with the seconds each had left), and when (`status_moved`).
    pub status_told: Option<(Vec<(String, f32)>, Instant)>,

    /// Track 11 — player-owned pet. `None` for world-spawned enemies
    /// (the default); `Some(owner_char_id)` for pets summoned via
    /// PET_SUMMON. Owner determines despawn-on-disconnect and (later)
    /// follow-and-attack AI; identity also drives id partition
    /// (>= PET_ID_BASE).
    pub owner: Option<EntityId>,

    /// Track 12 Piece A — sticky timestamp set when the owner issues
    /// a PetCommand (Attack or Back). The pre-AI inheritance pass
    /// skips re-targeting from `last_attacked_enemy` while this is
    /// within `PET_COMMAND_STICKY_SECS`, so a commanded target isn't
    /// blown away every tick.
    pub command_at: Option<Instant>,

    /// Track 12 Piece C — charm expiration. `Some(when)` on a pet
    /// produced by the PET_CHARM re-key path; the charm-sweep
    /// despawns the pet (mob "runs away") once this passes.
    /// `None` for normal summoned pets and world-spawned enemies.
    pub charm_expires_at: Option<Instant>,
    /// The damage ledger (`aggro`) the mob carried when it was charmed, kept
    /// on the pet and given back by `released_from_charm`. Without it a charm
    /// wiped the record of who had hurt the mob while keeping its wounds, so
    /// charming a nearly dead mob and letting it go took the kill from
    /// whoever did the work (and since a new charm releases the old one at
    /// once, that took two casts). Empty for everything but a charmed pet.
    /// `tick::wipe_hate` clears a player from it as from the live ledger.
    pub charm_ledger: HashMap<EntityId, f32>,
    /// Whom the mob hated when it was charmed, and how much (`threat`), kept
    /// and given back with the ledger. The two are not the same: what a pet
    /// did stands in the ledger under its owner, and here under the pet.
    pub charm_hate: HashMap<EntityId, f32>,
    /// What players have taken off a charmed mob (`hurt_by`), which it has
    /// back when it is handed back. They struck at somebody's pet, which
    /// struck nobody for it: two friends with /pvp on, one of them its
    /// charmer, could bring any creature down to its last hit point while it
    /// sat there, and have the whole kill for one blow more (a review,
    /// 2026-12-31).
    pub charm_wounds: f32,
    /// Whether the mob stood in a safe area when it was charmed. One that did
    /// not, and is let go in one, was brought there (`return_charmed_mob`).
    pub charmed_in_town: bool,
    /// What the mob had used of its second of grace when it was charmed
    /// (`grace_used`), kept on the pet and given back with the ledger: a mob
    /// held below its target is no fresher for having been charmed there.
    pub charm_grace: f32,
    /// Named-mob enrage. `None` for ordinary mobs and for named mobs whose
    /// `enrage_threshold` is 0. Once it fires it stays on for the rest of the
    /// life — enrage is a last stand, not a temporary buff, so unlike
    /// `active_cc` it has no expiry.
    pub enrage: Option<EnrageState>,

    /// Track 15.3 — pet stance. Set by `PetCommand::Guard` / `Sit` /
    /// `Back` (the latter restores Follow). Defaults to Follow on
    /// spawn. Non-pet entities leave this at Follow and the AI never
    /// reads it.
    pub stance: PetStance,

    /// Track 13 — primary stats. `stats` is the live value (base +
    /// active buff deltas); `base_stats` is the unbuffed baseline.
    /// World enemies leave both at zero (they never read stats); pets
    /// get a level-derived base on summon. Melee damage adds the STR
    /// buff delta `(stats.strength - base_stats.strength) / 5` on top of
    /// `mob.dmg`, mirroring `combat::calc_swing` while preserving the
    /// authored pet damage when unbuffed (delta 0).
    pub stats: PrimaryStats,
    pub base_stats: PrimaryStats,

    /// Track 13 — beneficial buffs applied to a pet (ALLY buffs cast on
    /// it). Empty for world enemies (never buffed). Ticked alongside the
    /// AI; StatBuff entries also mutate `stats` / `max_hp` on apply and
    /// undo on expire. Pet-irrelevant effects (mp regen, accuracy/crit)
    /// aren't routed here — pets have no mana / crit model.
    pub active_buffs: Vec<ActiveBuff>,

    /// Since when, and toward what, this entity has been held by the slope
    /// rule or by what stands on the ground (`StuckClock`); `None` while it
    /// is getting somewhere.
    pub stuck: Option<StuckClock>,

    /// What a stuck clock that was put aside had used of its second of grace
    /// (`EVADE_GRACE_SECS`), and when; `None` while a clock runs. A clock that
    /// starts within `MOB_STUCK_SECS` of that carries on from there: the
    /// second is one a hold, not one a clock. Without it a new clock, with a
    /// new second in which every blow lands, was to be had for the asking by
    /// players the mob could not reach: two of them on one rock taking turns
    /// to be given up on, or out-hating each other; one walking a metre nearer
    /// along a roof, or behind a fence (the review of 2026-12-22). `let_go`
    /// says when it is given back.
    pub held_carry: Option<HeldCarry>,

    /// Whether the ground itself has refused it a step since it was last free
    /// (`let_go`): a face, or swimming depth. Only then is it asked whether
    /// the ground lies between it and its target (`cut_off_from`). Hills,
    /// ponds and gullies lie on the straight line of half of all chases, and
    /// a mob that had only bumped a tree evaded for as long as one did.
    pub held_by_ground: bool,

    /// Whether it has been turned off somebody it was kept from (`kept_from`),
    /// onto somebody else, since it was last free. The way back to somebody
    /// it cannot get to is no way to them, however free its first metres: two
    /// out of its reach in two places drew it to and fro between them, open
    /// all the way each time. So the ground between is asked about from then
    /// on, whether or not it has stopped the mob yet (`cut_off_from`).
    pub drawn_off: bool,

    /// Where whoever it is after stood in its last tick after them. What it is
    /// turned off when they are gone is a place, and whether it was kept from
    /// it is asked of that place (`kept_off`).
    pub target_at: Option<Vec3f>,

    /// Since when each of its steps has been taken as aimed (`Stride::Clear`),
    /// while it is held or lately was; `None` after one that was not. A
    /// second of them and it is free.
    pub clean_since: Option<Instant>,

    /// Whether it is cut off from its goal (`cut_off_from`), asked while it is
    /// held or lately was, or is under something its goal stands on. `step_on`'s
    /// word to the stuck clock, and `held_still`'s when it can take no step.
    /// No distance made good is progress toward a goal like that, and neither
    /// a root nor a stun stops the clock.
    pub cut_off: bool,

    /// How its own walk to its goal ends, when it last looked (`way_shut`).
    pub look: Option<Look>,

    /// The way this entity is walking along something that held its step
    /// (`step_on`): a unit direction on the ground plane, `None` while its
    /// steps go as aimed. It keeps on that way until its run at its goal is
    /// clear, so it follows a wall to its end and does not dither at it.
    pub detour: Option<(f32, f32)>,

    /// The shut door this entity's last step was held at, if it is one that
    /// opens doors (`MobTemplate::opens_doors`): the tick's AI step takes it
    /// and has the door opened (tick/doors.rs).
    pub held_at_door: Option<u16>,

    /// The doors it has found lead it nowhere, or has gone through, and where
    /// whoever it is after stood then (`step_on`): wall to it, open or shut,
    /// while they stay there (`DOOR_SHUN_M`), and forgotten at its first step
    /// after they have left.
    pub shuns: Option<(ShutDoors, Vec3f)>,

    /// The doorway it is making for, and where whoever it is after stood when
    /// it chose it (`step_on`): kept while they stay about there
    /// (`DOOR_THROUGH_M`).
    pub through: Option<(Through, Vec3f)>,

    /// Its last step brought it through the doorway it was making for
    /// (`step_on`): that is progress, and `stuck_too_long` puts its clock
    /// aside for it.
    pub came_through: bool,

    /// A wanderer's region and where it is in its walk (`roam.rs`,
    /// `tick_roam`); `None` for a camp mob, a dev spawn and a summoned pet.
    /// A charmed wanderer keeps it (and does not walk: it is a pet) so the
    /// mob handed back is a wanderer again.
    pub roam: Option<Roam>,

    /// Where it is making room to among the others striking at its target,
    /// and when it next looks for room (`spread.rs`). Nothing here is read by
    /// what judges whether it can get to its target.
    pub spread: spread::Spread,

    /// Its dealings with the route map: the route it is on, the question it
    /// has for the map, the last answer (entity/route.rs).
    pub route: route::Routed,
}

/// How a mob's or pet's step went (`Entity::step_on`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stride {
    /// Taken as aimed, nothing in the way (and, for a held mob, nothing
    /// between it and its goal).
    Clear,
    /// Turned aside by something but still most of the way (a glance off a
    /// trunk, a slide along a face at a shallow angle): getting on with it,
    /// and not a clear run either.
    Glance,
    /// Refused by the slope rule, held by something on the ground, or along
    /// a wall: not getting on with it.
    Held,
}

/// The stuck clock (the first hills): started by a step that did not get on
/// with it (the slope rule refused it at a face, or something on the ground
/// held it and it is walking round), and kept until the entity comes
/// `STUCK_PROGRESS_M` closer to the same goal than it was then, has had
/// `STUCK_CLEAN_SECS` of steps all taken as aimed (`Stride::Clear`), or swings
/// at somebody (`Entity::let_go`); a change of goal hands it on, and coming
/// within reach does not stop it. Read against `MOB_STUCK_SECS`. One step taken does not
/// stop it: a mob sliding along a face's foot after a player walking the lip
/// above moves, and gets no closer. A whole second of clear steps does: a mob
/// that bumped one tree in a chase and has run freely since is not held,
/// however fast its target runs. A step counts toward that second only when
/// the whole way to the goal is open, and glances never do: a mob circling a
/// crate or a roof whose top holds its target glances off its sides, swings
/// wide at its corners and runs back in, and never has the way open (the
/// integration test of 2026-12-12, where the clock was cleared every lap and
/// the mob never gave up, so a player on the crate could chip it down at no
/// risk).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StuckClock {
    pub since: Instant,
    /// The target or owner it was heading for, or `None` for its home.
    pub goal: Option<EntityId>,
    /// Its distance to the goal when the clock started.
    pub start_dist: f32,
    /// The last step that did not get on with it (`Entity::is_evading`).
    pub last_refused: Instant,
}

/// What is left of a stuck clock that was put aside (`Entity::held_carry`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeldCarry {
    /// When it was put aside, or the last tick the mob stood rooted or frozen
    /// since.
    pub aside: Instant,
    /// How much of its second of grace the clock had used, seconds.
    pub used: f32,
    /// The clock's last held step: the mob evades until
    /// `EVADE_REFUSAL_RECENT_SECS` after it, clock or no clock. `None` when
    /// what it carries is from before a charm.
    pub last_refused: Option<Instant>,
}

impl StuckClock {
    /// How much of its second of grace (`EVADE_GRACE_SECS`) this clock has
    /// used by `now`.
    fn grace_used(&self, now: Instant) -> f32 {
        now.duration_since(self.since)
            .as_secs_f32()
            .min(crate::world::EVADE_GRACE_SECS)
    }
}

/// `secs` before `now` (or `now`, on a machine that has not been up that
/// long).
fn back(now: Instant, secs: f32) -> Instant {
    now.checked_sub(std::time::Duration::from_secs_f32(secs.max(0.0)))
        .unwrap_or(now)
}

/// Track 13 — five-stat block carried by an Entity. Used by pets so
/// ALLY stat buffs apply the same way they do to a player
/// `PerConnection`; zero for world enemies.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrimaryStats {
    pub strength: i32,
    pub agility: i32,
    pub intelligence: i32,
    pub wisdom: i32,
    pub constitution: i32,
}

/// Outcome of one AI tick. Carries the events the tick loop needs to
/// fan out after the per-entity mutation pass.
#[derive(Debug, Default)]
pub struct AiEvents {
    /// `Some(new_target)` when this tick changed the entity's target
    /// (which may be `Some(id)` for a fresh acquisition or `None` for a
    /// drop). `None` (outer) means no change this tick.
    pub target_changed: Option<Option<EntityId>>,
    /// Filled when the entity's Attack state fired a melee swing this
    /// tick.
    pub hit: Option<HitIntent>,
    /// The mob reached home from a leash this tick and healed to full, or
    /// was held on its routes so long that it is whole again where it walks
    /// (`route::HEALS_AFTER`): its HP is told to every player, or their bars
    /// keep the HP it left with.
    pub healed_home: bool,
}

/// A named mob's enrage, once it has fired.
///
/// Deliberately not modelled as an `ActiveCc` or a buff: those expire, and
/// enrage does not. It is the mob's last stand, so it lasts until death. The
/// multipliers are read every tick by `melee_swing_damage` and by the chase /
/// leash speed lookups.
#[derive(Debug, Clone, Copy)]
pub struct EnrageState {
    pub damage_mult: f32,
    pub speed_mult: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct HitIntent {
    pub target: EntityId,
    pub amount: i32,
}

impl Entity {
    pub fn from_spawn(
        spawn_point_idx: usize,
        spawn_pos: Vec3f,
        mob: MobTemplate,
        now: Instant,
    ) -> Self {
        let id = mint_enemy_id();
        let hp = mob.hp;
        let named = mob
            .named_id
            .as_deref()
            .and_then(crate::world::named::lookup);
        let mut e = Self {
            id,
            spawn_point_idx,
            spawn_pos,
            pos: spawn_pos,
            yaw: 0.0,
            hp,
            max_hp: hp,
            state: EnemyState::Idle,
            target: None,
            aggro: HashMap::new(),
            threat: HashMap::new(),
            last_attack_at: None,
            state_entered_at: now,
            mob,
            seq: 0,
            last_bcast_pos: spawn_pos,
            last_bcast_yaw: 0.0,
            last_bcast_at: None,
            active_cc: Vec::new(),
            active_dots: Vec::new(),
            status_told: None,
            owner: None,
            command_at: None,
            charm_expires_at: None,
            charm_ledger: HashMap::new(),
            charm_hate: HashMap::new(),
            charm_wounds: 0.0,
            charmed_in_town: false,
            charm_grace: 0.0,
            enrage: None,
            stance: PetStance::Follow,
            stats: PrimaryStats::default(),
            base_stats: PrimaryStats::default(),
            active_buffs: Vec::new(),
            stuck: None,
            held_carry: None,
            held_by_ground: false,
            drawn_off: false,
            target_at: None,
            clean_since: None,
            cut_off: false,
            look: None,
            detour: None,
            held_at_door: None,
            shuns: None,
            through: None,
            came_through: false,
            roam: None,
            spread: spread::Spread::default(),
            route: route::Routed::default(),
        };
        // Single choke point for both spawn paths (camp spawner and dev
        // spawn), so a named mob is scaled exactly once no matter how it
        // entered the world.
        if let Some(n) = named {
            e.apply_named(n);
        }
        e
    }

    /// Track 11 — instantiate a player-owned pet. Uses the pet id
    /// partition (`>= PET_ID_BASE`) so the client routes pet-related
    /// broadcasts separately from enemies. `spawn_point_idx` is set
    /// to `usize::MAX` since pets aren't tied to a respawn point;
    /// nothing in the code path that consumes this field runs for
    /// pets (corpse cleanup arms by id partition for the despawn
    /// fan-out instead).
    pub fn from_pet_summon(owner: EntityId, pos: Vec3f, mob: MobTemplate, now: Instant) -> Self {
        let id = mint_pet_id();
        let hp = mob.hp;
        // Track 13 — pets get a level-derived primary-stat baseline so
        // ALLY stat buffs have something to add to. The absolute value is
        // display-facing only; melee damage uses the buff delta over this
        // baseline, so an unbuffed pet still deals exactly `mob.dmg`.
        let s = 50 + mob.level as i32 * 2;
        let base = PrimaryStats {
            strength: s,
            agility: s,
            intelligence: s,
            wisdom: s,
            constitution: s,
        };
        Self {
            id,
            spawn_point_idx: usize::MAX,
            spawn_pos: pos,
            pos,
            yaw: 0.0,
            hp,
            max_hp: hp,
            state: EnemyState::Idle,
            target: None,
            aggro: HashMap::new(),
            threat: HashMap::new(),
            last_attack_at: None,
            state_entered_at: now,
            mob,
            seq: 0,
            last_bcast_pos: pos,
            last_bcast_yaw: 0.0,
            last_bcast_at: None,
            active_cc: Vec::new(),
            active_dots: Vec::new(),
            status_told: None,
            owner: Some(owner),
            command_at: None,
            charm_expires_at: None,
            charm_ledger: HashMap::new(),
            charm_hate: HashMap::new(),
            charm_wounds: 0.0,
            charmed_in_town: false,
            charm_grace: 0.0,
            enrage: None,
            stance: PetStance::Follow,
            stats: base,
            base_stats: base,
            active_buffs: Vec::new(),
            stuck: None,
            held_carry: None,
            held_by_ground: false,
            drawn_off: false,
            target_at: None,
            clean_since: None,
            cut_off: false,
            look: None,
            detour: None,
            held_at_door: None,
            shuns: None,
            through: None,
            came_through: false,
            roam: None,
            spread: spread::Spread::default(),
            route: route::Routed::default(),
        }
    }

    /// A charm ending: the pet becomes the enemy it was (user call
    /// 2026-10-06, EQ's rule; the v1 "mob runs away" despawn is gone). A
    /// fresh enemy id (ids are never reused), the camp slot and home position
    /// the charm carried along, the pet's position, the same template, and the
    /// damage ledger and the hate it had when charmed (`charm_ledger`,
    /// `charm_hate`). It is as hurt as the pet, but for what players did to
    /// that (`charm_wounds`).
    /// `from_spawn`'s named scaling is skipped on purpose:
    /// `apply_named` multiplied this template's hp and dmg in place when the
    /// mob first spawned and the charm cloned it scaled, so a second pass
    /// would double a named mob. Hostility is the caller's choice (`turn_on`):
    /// an owner who logged out is not there to be hated.
    pub fn released_from_charm(pet: &Entity, now: Instant) -> Self {
        let mut mob = pet.mob.clone();
        let named_id = mob.named_id.take();
        let mut e = Self::from_spawn(pet.spawn_point_idx, pet.spawn_pos, mob, now);
        e.mob.named_id = named_id;
        e.pos = pet.pos;
        e.yaw = pet.yaw;
        e.last_bcast_pos = pet.pos;
        // What a buff had added to the pet ends here with the buff. (It stayed
        // on the creature, and a charm and a buff a minute made the weakest in
        // a camp as tough as anybody liked; a review, 2026-12-31.)
        let buffed = |b: &ActiveBuff| match b.effect {
            BuffEffect::StatBuff { max_hp_delta, .. } => max_hp_delta,
            _ => 0.0,
        };
        e.max_hp = (pet.max_hp - pet.active_buffs.iter().map(buffed).sum::<f32>()).max(1.0);
        e.hp = (pet.hp + pet.charm_wounds).min(e.max_hp);
        // Who had hurt it before the charm still has (see `charm_ledger`),
        // and it hates whom it hated (`charm_hate`); and what it had used of
        // its second is used (`charm_grace`).
        e.aggro = pet.charm_ledger.clone();
        e.threat = pet.charm_hate.clone();
        if pet.charm_grace > 0.0 {
            e.held_carry = Some(HeldCarry {
                aside: now,
                used: pet.charm_grace,
                last_refused: None,
            });
        }
        // A wanderer is a wanderer again, its walk forgotten. Its home is the
        // one it had when charmed, never where the charm ended (often in
        // town, where the charmer took it).
        e.roam = pet.roam.map(Roam::rested);
        e
    }

    /// A charm that breaks sends the mob straight for the one who charmed it,
    /// whom it hates as much as anybody.
    /// Threat is what the AI reads for its target; the `aggro` ledger stays
    /// untouched because the charmer has dealt it no damage.
    pub fn turn_on(&mut self, former_owner: EntityId, now: Instant) {
        let most = self.threat.values().copied();
        let hate = most.fold(self.max_hp.max(1.0), f32::max);
        self.threat.insert(former_owner, hate);
        self.target = Some(former_owner);
        self.transition(EnemyState::Chase, now);
    }

    /// No charmer to go for (they logged out, or ported away): the returned
    /// mob is one that has lost its target (`next_hater_or_home`, in its next
    /// tick). It goes for whoever of those it hated before the charm is
    /// there. (It walked home from them, and a mob on its way home cannot
    /// be hurt and is whole when it is there: whoever charmed what others had
    /// all but killed, and logged out, had undone it all; 2026-12-31.)
    ///
    /// With none of them there it walks home, rather than standing wherever
    /// the pet happened to be (playtest 2026-10-07, the walk-away and quit
    /// cases should look the same). One that is home already is there in the
    /// tick after, and healed as any mob is that gets home. (It stood there as
    /// wounded as its charmer had left it, with nobody on its list, to be
    /// killed in as many sittings as anyone liked: rooted at home, struck,
    /// charmed, and the charmer gone; the review of 2026-12-23.)
    pub fn lost_its_charmer(&mut self, now: Instant) {
        self.target = None;
        self.transition(EnemyState::Chase, now);
    }

    /// `who` takes `amount` off it: with a blow, a spell, a DoT or a shield of
    /// theirs, or through their pet. What came off is their claim to the kill
    /// (`aggro`, `tick/kills.rs::credited`), and no more: until 2026-12-31 the
    /// last blow counted for all it rolled, and one big spell at a creature
    /// with a few hit points left had the kill from whoever had brought it to
    /// that.
    ///
    /// Returns what came off. What it holds against them for it is another
    /// matter, and the caller's (`threat`).
    pub fn hurt_by(&mut self, who: Option<EntityId>, amount: f32) -> f32 {
        let left = (self.hp - amount.max(0.0)).max(0.0);
        let came_off = self.hp - left;
        self.hp = left;
        if self.charm_expires_at.is_some() {
            self.charm_wounds += came_off;
        }
        if let Some(who) = who.filter(|_| came_off > 0.0) {
            *self.aggro.entry(who).or_insert(0.0) += came_off;
        }
        came_off
    }

    /// Somebody did something to it that it resents: so much `hate` for them
    /// on its list, and never less than a missed swing leaves. (A root, a
    /// snare, a mez or a slow does no damage. What it left was an entry of
    /// nothing: an idle mob did not stir for it, and yet whoever cast it was
    /// on its list for good, hunted when they came to board a vehicle and
    /// answering for a stranger's kill; the review of 2026-12-23.)
    pub fn resent(&mut self, who: EntityId, hate: f32) {
        *self.threat.entry(who).or_insert(0.0) += hate.max(1.0);
    }

    /// Track 13 — add a stat buff's deltas to the pet's live stats +
    /// max_hp. Mirror of `buffs::apply_stat_deltas` for a connection.
    /// `max_mp_delta` is ignored — pets have no mana pool.
    pub fn apply_stat_deltas(&mut self, s: i32, a: i32, i: i32, w: i32, c: i32, max_hp_delta: f32) {
        self.stats.strength += s;
        self.stats.agility += a;
        self.stats.intelligence += i;
        self.stats.wisdom += w;
        self.stats.constitution += c;
        self.max_hp = (self.max_hp + max_hp_delta).max(1.0);
    }

    /// Track 13 — reverse a stat buff's deltas (expire / refresh).
    /// Clamps current hp against the reduced max_hp.
    pub fn undo_stat_deltas(&mut self, s: i32, a: i32, i: i32, w: i32, c: i32, max_hp_delta: f32) {
        self.stats.strength -= s;
        self.stats.agility -= a;
        self.stats.intelligence -= i;
        self.stats.wisdom -= w;
        self.stats.constitution -= c;
        self.max_hp = (self.max_hp - max_hp_delta).max(1.0);
        if self.hp > self.max_hp {
            self.hp = self.max_hp;
        }
    }

    /// Track 13 — apply (or refresh) a buff on this pet. A same-named
    /// re-cast undoes the old stat deltas before applying the new ones,
    /// so refresh never double-stacks. Mirrors the connection-side
    /// `apply_buff` + `apply_stat_buff` in tick/spell_buffs.rs.
    pub fn apply_buff(&mut self, buff: ActiveBuff) {
        if let Some(idx) = self.active_buffs.iter().position(|b| b.name == buff.name) {
            if let BuffEffect::StatBuff {
                strength,
                agility,
                intelligence,
                wisdom,
                constitution,
                max_hp_delta,
                ..
            } = self.active_buffs[idx].effect
            {
                self.undo_stat_deltas(
                    strength,
                    agility,
                    intelligence,
                    wisdom,
                    constitution,
                    max_hp_delta,
                );
            }
            self.active_buffs.remove(idx);
        }
        if let BuffEffect::StatBuff {
            strength,
            agility,
            intelligence,
            wisdom,
            constitution,
            max_hp_delta,
            ..
        } = buff.effect
        {
            self.apply_stat_deltas(
                strength,
                agility,
                intelligence,
                wisdom,
                constitution,
                max_hp_delta,
            );
        }
        self.active_buffs.push(buff);
    }

    /// Track 13 — tick this pet's active buffs by `dt`: apply HoT heal,
    /// decrement durations, and remove + undo expired entries (StatBuff
    /// deltas are reversed on expire). Returns `(hp_changed, set_changed)`
    /// so the caller fans a HealthUpdate / BuffSnapshot. No-op (returns
    /// false,false) when there are no buffs — the common case for enemies.
    pub fn tick_buffs(&mut self, dt: f32) -> (bool, bool) {
        if self.active_buffs.is_empty() {
            return (false, false);
        }
        // Decrement durations + accumulate whole-HP HoT heals (sub-1-HP
        // remainders carry in tick_acc, matching the connection buff tick).
        let mut heal: f32 = 0.0;
        for b in self.active_buffs.iter_mut() {
            b.remaining -= dt;
            if let BuffEffect::Hot { hps } = b.effect {
                b.tick_acc += hps * dt;
                if b.tick_acc >= 1.0 {
                    let whole = b.tick_acc.floor();
                    b.tick_acc -= whole;
                    heal += whole;
                }
            }
        }
        // Remove expired; reverse StatBuff deltas first so stats/max_hp
        // return to baseline.
        let mut set_changed = false;
        let mut i = 0;
        while i < self.active_buffs.len() {
            if self.active_buffs[i].remaining <= 0.0 {
                if let BuffEffect::StatBuff {
                    strength,
                    agility,
                    intelligence,
                    wisdom,
                    constitution,
                    max_hp_delta,
                    ..
                } = self.active_buffs[i].effect
                {
                    self.undo_stat_deltas(
                        strength,
                        agility,
                        intelligence,
                        wisdom,
                        constitution,
                        max_hp_delta,
                    );
                }
                self.active_buffs.remove(i);
                set_changed = true;
            } else {
                i += 1;
            }
        }
        let mut hp_changed = false;
        if heal > 0.0 {
            let new_hp = (self.hp + heal).min(self.max_hp);
            if new_hp != self.hp {
                self.hp = new_hp;
                hp_changed = true;
            }
        }
        // A stat-buff expire may have lowered max_hp (and clamped hp) — fan
        // a HealthUpdate so the bar reflects the new cap.
        if set_changed {
            hp_changed = true;
        }
        (hp_changed, set_changed)
    }

    pub fn is_pet(&self) -> bool {
        self.owner.is_some()
    }

    pub fn is_alive(&self) -> bool {
        !matches!(self.state, EnemyState::Dead)
    }

    /// WoW's evade (the user's call, 2026-11-05): a mob that cannot fight
    /// back takes no damage. True while it walks home (`Leash`), and while
    /// something holds it out of its target's reach: held past
    /// `EVADE_GRACE_SECS` and refused within `EVADE_REFUSAL_RECENT_SECS`. A
    /// target that comes within its reach ends that when it swings at them
    /// (`tick_attack`) or has stood there for those same few ticks, not by
    /// touching it; and one who comes out where it can get to them, when they
    /// have been there for that long. (A tick would do before, and a tick is
    /// enough for a whole group's swings and casts to land in.)
    /// Without it, a caster on a ledge above a mob nuked it for the 8 s it was
    /// held and the whole walk home, and a mob pulled past its leash could be
    /// nuked all the way home; neither ever hit back. Never a pet: a pet has
    /// an owner to answer for it. Every place that damages a mob reads this
    /// (the swing, the pet's swing, the spell pre-flight, an AoE's victims, a
    /// DoT's tick).
    pub fn is_evading(&self, now: Instant) -> bool {
        if self.is_pet() {
            return false;
        }
        match self.state {
            EnemyState::Leash => true,
            EnemyState::Chase | EnemyState::Attack => {
                let last_refused = self
                    .stuck
                    .map(|c| c.last_refused)
                    .or(self.held_carry.and_then(|c| c.last_refused));
                last_refused.is_some_and(|at| {
                    self.grace_used(now) >= crate::world::EVADE_GRACE_SECS
                        && now.duration_since(at).as_secs_f32()
                            <= crate::world::EVADE_REFUSAL_RECENT_SECS
                })
            }
            _ => false,
        }
    }

    pub fn transition(&mut self, new_state: EnemyState, now: Instant) {
        if self.state == new_state {
            return;
        }
        // A mob that starts walking home sheds every DoT on it (spell batch
        // step 5): tagging a mob and letting it leash to death from safety
        // would otherwise pay full rewards for no risk. A dead one has
        // nothing left to tick.
        if matches!(new_state, EnemyState::Leash | EnemyState::Dead) {
            self.active_dots.clear();
        }
        self.state = new_state;
        self.state_entered_at = now;
        // In reach of its target and out of it again is one fight.
        if !matches!(new_state, EnemyState::Chase | EnemyState::Attack) {
            self.let_go();
            self.target_at = None;
            self.shuns = None;
            self.through = None;
        }
        self.came_through = false;
        self.detour = None;
        self.held_at_door = None;
        self.spread.stop();
        self.route.stop();
    }

    /// Nothing holds this entity: the clock, what it used of its second, where
    /// it was held and by what are all forgotten, and the next thing that
    /// holds it has its second (`EVADE_GRACE_SECS`).
    ///
    /// Four things let go of a mob, and nothing else does: a swing of its own
    /// (`tick_attack`: it has somebody to strike at), a second of running
    /// free, as long without being held again as it takes to give up (both
    /// `stuck_too_long`), and the end of the fight (`transition`). Everything
    /// else a player can do to one that cannot get to them was at some time a
    /// new second of blows for the asking: walking a metre nearer, taking
    /// turns, a root, a stun, a charm, a step into its reach and out again.
    fn let_go(&mut self) {
        self.stuck = None;
        self.held_carry = None;
        self.held_by_ground = false;
        self.drawn_off = false;
        self.clean_since = None;
        self.cut_off = false;
        self.look = None;
        self.route.let_go();
    }

    /// What a shut door is to this entity's steps toward somebody at `goal`:
    /// one it opens, or wall.
    fn doors(&self, goal: Vec3f) -> Doors {
        if !self.mob.opens_doors() {
            return Doors::Wall;
        }
        Doors::Opens(
            self.shuns
                .filter(|(_, at)| at.distance_to(goal) < crate::world::DOOR_SHUN_M)
                .map_or(ShutDoors::NONE, |(shut, _)| shut),
        )
    }

    /// `door` leads it nowhere while whoever it is after stays about `goal`.
    fn shun(&mut self, door: u16, goal: Vec3f) {
        let (shut, at) = self
            .shuns
            .filter(|(_, at)| at.distance_to(goal) < crate::world::DOOR_SHUN_M)
            .unwrap_or((ShutDoors::NONE, goal));
        self.shuns = Some((shut.with(door), at));
        // What it saw of its way, it saw with that door a door; and the way
        // it was going along the wall may have been the way to it.
        self.look = None;
        self.detour = None;
    }

    /// The doorway it is making for on its way to somebody at `goal`.
    fn through_for(&self, goal: Vec3f) -> Option<Through> {
        self.through
            .filter(|(_, at)| at.distance_to(goal) < crate::world::DOOR_THROUGH_M)
            .map(|(through, _)| through)
    }

    /// Its feet as they stand, for a step toward somebody at `goal`.
    fn feet(&self, goal: Vec3f) -> Feet {
        Feet {
            at: self.pos,
            detour: self.detour,
            swims: self.is_pet(),
            doors: self.doors(goal),
            through: self.through_for(goal),
        }
    }

    /// The same feet for a walk it takes in its head (`own_walk`).
    fn feet_in_its_head(&self, goal: Vec3f) -> Feet {
        let feet = self.feet(goal);
        Feet {
            swims: false,
            doors: feet.doors.in_its_head(),
            ..feet
        }
    }

    /// Held, or held a moment ago and not free since.
    fn held_lately(&self) -> bool {
        self.stuck.is_some() || self.held_carry.is_some()
    }

    /// How much of its second of grace it has used by `now`, held or lately
    /// held.
    pub fn grace_used(&self, now: Instant) -> f32 {
        match (self.stuck, self.held_carry) {
            (Some(c), _) => c.grace_used(now),
            (None, Some(carry)) => carry.used,
            (None, None) => 0.0,
        }
    }

    /// The clock stops and what it used of its second stays used.
    fn put_clock_aside(&mut self, now: Instant) {
        if let Some(c) = self.stuck.take() {
            self.held_carry = Some(HeldCarry {
                aside: now,
                used: c.grace_used(now),
                last_refused: Some(c.last_refused),
            });
        }
    }

    /// One step of `step` metres toward `goal`, standing on the ground: where
    /// its feet take it (`Feet::step`), and what that says of its chase.
    ///
    /// Returns how the step went (`Stride`): taken as aimed, turned aside but
    /// still most of the way (a glance off a trunk), or held. A step the slope
    /// rule refused, a held one, and every step along a wall are held: the
    /// stuck clock starts on those, and the evade rule reads them as "not on
    /// a clear run at its target". So is any step at all, however freely
    /// taken, of a mob that has been held and that something still keeps from
    /// its goal: no straight walk gets it there (`cut_off_from`), or its own
    /// ends before it does (`way_shut`).
    ///
    /// A land creature never stands in swimming depth (world/water.rs). One
    /// that finds itself there (a charm that ended out in a lake, where the
    /// pet it was swam with its owner) is set down ashore before it takes a
    /// step (`ashore`), and goes on from there the next tick. Held where it
    /// was by its own rule, it evaded for `MOB_STUCK_SECS` and warped home.
    ///
    /// One that opens doors (`MobTemplate::opens_doors`) looks for its way as if
    /// they all stood open, so along a wall a shut door is where the wall ends;
    /// held at one its way leads through it asks for it to be opened
    /// (`held_at_door`) and stands there until it is, the next tick. To one
    /// that does not, a shut door is wall.
    ///
    /// Its way leads through a door where the walk it takes in its head, with
    /// the doors it opens open, gets it to its target (`own_walk`). A door
    /// that walk does not get it through to them is wall to it while they stay
    /// where they are (`shuns`), and it goes on along the wall as an animal
    /// does. (It opened every door it was held at: it walked into a house that
    /// only stood between it and somebody, was held at the far wall and gave
    /// up in there, where a wolf walked round the house and fought; found
    /// 2026-12-23.) A pet asks for every door it is held at, as before: its
    /// owner came that way.
    fn step_on(
        &mut self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
        step: f32,
    ) -> Stride {
        // Whoever it is after has left where they stood when it found those
        // doors led it nowhere, or went through them: they are doors again,
        // and stay doors if its target comes back there. (They were only left
        // out while the target was away, and were wall again the moment it
        // stood there again. A mob that had followed its target back through
        // such a door, standing open, was in the doorway when the leaf became
        // wall to it, and its next step put it out of the leaf as out of any
        // solid: half a metre in a tick, and 0.9 m up a steep bank. The
        // fuzzer, 2026-12-24.)
        if self
            .shuns
            .is_some_and(|(_, at)| at.distance_to(goal) >= crate::world::DOOR_SHUN_M)
        {
            self.shuns = None;
        }
        self.cut_off = false;
        // (A creature on a bridge over the water is not in it.)
        if !self.is_pet()
            && terrain
                .float_height(self.pos.x, self.pos.z)
                .is_some_and(|float| self.pos.y <= float + 0.05)
        {
            let shore = Self::ashore(terrain, self.pos, self.spawn_pos);
            if terrain.float_height(shore.x, shore.z).is_some() {
                // Nowhere to go (its home is under water too): held, as any
                // land creature at swimming depth is.
                self.held_by_ground = true;
                return Stride::Held;
            }
            self.pos = shore;
            self.detour = None;
            return Stride::Clear;
        }
        self.held_at_door = None;
        let held_lately = self.held_lately();
        // Its target stands out of its reach on something over the mob's
        // own head: a bridge it has walked under, a roof it is inside under.
        // Its steps there are as free as steps get and bring it no nearer to
        // striking, whatever the target does up there, so they are held from
        // the first of them, with no need of a bump first: a mob trailing a
        // target who paces a bridge or circles a roof is never straight under
        // it and never bumps anything (2026-12-22: open to every blow from
        // above for as long as the target kept walking). And the other way
        // up, on a floor over its target's head (`over_their_head`).
        let under_it = self.under_its_perch(terrain, goal) || self.over_their_head(terrain, goal);
        // Held, and cut off from its target: no step gets on with reaching
        // it, however freely it is taken. A mob circling a crate swings wide
        // at each corner and runs back in for up to a second without a step
        // refused; one on a point of land crosses it from shore to shore
        // after a swimmer going round. In each of those gaps it could be hit
        // at no risk (2026-12-22; a server run on Windows ticked too slowly
        // to show the first).
        self.cut_off = under_it || (held_lately && self.cut_off_from(terrain, goal));
        // Or held, and its own walk ends before it gets there: held yet,
        // whether or not this step meets what that ends at. (Swinging wide at
        // the corner of a pen its target is shut in, it runs back in at the
        // next side of it; and somebody running up and down behind a long wall
        // has it slide along after them.)
        let mut held_yet = self.cut_off || (held_lately && self.way_shut(terrain, goal));

        /// How many doors it weighs in one step, at most.
        const WEIGHED: usize = 3;
        let mut weighed = 0;
        let mut by_door;
        let (feet, went) = loop {
            let mut feet = self.feet(goal);
            by_door = feet.through.is_some();
            let mut went = feet.step(terrain, goal, step);
            let Some(door) = went.door.filter(|_| self.hunting()) else {
                break (feet, went);
            };
            // (The door of the doorway it is making for is weighed already.)
            if feet.through.is_some_and(|through| through.door == door) {
                break (feet, went);
            }
            if weighed == WEIGHED {
                // One door after another that leads nowhere: it stands, held,
                // and asks for none of them this tick.
                went.door = None;
                break (feet, went);
            }
            weighed += 1;
            if self.own_walk(terrain, goal, self.feet_in_its_head(goal), None) == Walk::There {
                break (feet, went);
            }
            // Not from where it stands, a little to one side of the doorway
            // perhaps, where it does not fit through: lined up before it.
            if let Some(through) = feet
                .doorway_of(terrain, door)
                .and_then(|through| self.way_through(terrain, goal, through))
            {
                self.make_for(through, goal);
                continue;
            }
            self.shun(door, goal);
        };
        self.held_at_door = went.door;
        // What its feet did about the doorway they were making for: on toward
        // it, or through it, and then it is a door they do not turn back to.
        self.through = feet
            .through
            .map(|through| (through, self.through.map_or(goal, |(_, at)| at)));
        if feet.doors.shut() != self.doors(goal).shut() {
            let at = self
                .shuns
                .filter(|(_, at)| at.distance_to(goal) < crate::world::DOOR_SHUN_M)
                .map_or(goal, |(_, at)| at);
            self.shuns = Some((feet.doors.shut(), at));
            self.look = None;
        }
        held_yet |= went.met && self.met_something(terrain, goal);
        // On its way to a doorway it is on no run at its target, however
        // freely it steps: held, as it is along any wall, until it is
        // through. (Those steps went as aimed, at the place before the door,
        // so a creature coming round a house to its door could be struck all
        // the way, and where its clock ran out before it was round it had
        // been open for six seconds and went home: measured 2026-12-23, 26
        // of 600 chases after somebody in a one-room house.) The step that
        // brings it through is progress, as a metre nearer is
        // (`stuck_too_long`): one that came through late gave up a few steps
        // into the room.
        self.came_through = by_door && feet.through.is_none();
        held_yet |= by_door && !self.came_through;
        self.held_by_ground |= went.by_ground;
        self.detour = feet.detour;
        let from = std::mem::replace(&mut self.pos, feet.at);
        // Held, with a doorway near: whether it makes for it. (Asked of its
        // feet as they stand after the step, and never on a walk in its
        // head.)
        if self.hunting() && self.through.is_none() {
            if let Some(offer) = feet.doorway_near(terrain, goal, &went) {
                self.weigh_doorway(terrain, goal, offer);
            }
        }
        match went.stride {
            _ if held_yet => Stride::Held,
            // A held mob's step counts as a clear run only when the whole way
            // to its goal is open (asked only while its stuck clock runs): one
            // circling a crate whose top holds its target swings wide at each
            // corner, finds the next few metres open, runs back in straight
            // and is held again, a lap after lap of "clear" seconds that would
            // never let it give up.
            Stride::Clear
                if held_lately
                    && !terrain.obstacles().run_clear_at(
                        P2::of(from),
                        P2::of(goal),
                        BODY_RADIUS,
                        self.doors(goal).seen(Span::on_foot(from.y)),
                    ) =>
            {
                Stride::Glance
            }
            stride => stride,
        }
    }

    /// It is held and the doorway `offer` is near (`Feet::doorway_near`): it
    /// makes for the doorway where its own walk does not get it to whoever it
    /// is after and the walk through that door does; a door that leads
    /// nowhere is wall to it from then on (`shun`).
    ///
    /// (It found a door only where its run at its target led straight through
    /// one: held at the wall beside a door, with whoever it was after a few
    /// steps to one side of the doorway indoors, it went off along the wall,
    /// often the other way, and gave up. Of six hundred chases after somebody
    /// in a one-room house, from all round it, it got to them in 264; measured
    /// 2026-12-23.)
    fn weigh_doorway(
        &mut self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
        offer: Through,
    ) {
        // As it is going it gets there: round a crate, past a tree.
        let mut look = self.look_at(terrain, goal);
        look.ticks = look.ticks.saturating_add(1);
        self.look = Some(look);
        if look.ends == Walk::There {
            return;
        }
        match self.way_through(terrain, goal, offer) {
            Some(through) => self.make_for(through, goal),
            None => self.shun(offer.door, goal),
        }
    }

    /// The doorway `through`, gone through the way that leads it to somebody
    /// at `goal` (`leads`): as offered, or the other way; `None` where
    /// neither does.
    fn way_through(
        &self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
        through: Through,
    ) -> Option<Through> {
        [through, through.turned()]
            .into_iter()
            .find(|through| self.leads(terrain, goal, *through))
    }

    /// Whether the walk it takes in its head by way of `through` gets it to
    /// somebody at `goal`: to the place before that door, straight through
    /// it, and on as it goes.
    fn leads(
        &self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
        through: Through,
    ) -> bool {
        let feet = Feet {
            detour: None,
            through: Some(through),
            ..self.feet_in_its_head(goal)
        };
        /// All the time a clock has: the one its first step toward the door
        /// starts, if none runs yet (`step_on`). One that has run for a
        /// while has less, and then it gives up on the way, evading as it
        /// goes, where it would have given up at the wall.
        const WHOLE: u32 = (crate::world::MOB_STUCK_SECS * 1000.0) as u32
            / crate::world::TICK_DT.as_millis() as u32;
        self.own_walk(terrain, goal, feet, Some(WHOLE)) == Walk::There
    }

    /// It makes for the doorway `through` on its way to somebody at `goal`.
    fn make_for(&mut self, through: Through, goal: Vec3f) {
        self.through = Some((through, goal));
        // The way it was going along a wall is no way to that door, and what
        // it saw of its way it saw without it.
        self.detour = None;
        self.look = None;
    }

    /// Something has turned it aside that was not held before: whether that
    /// may be what keeps its target out of its reach, which holds it from this
    /// step on, whether it was stopped or slid along. (Sliding round a rock or
    /// along a wall after somebody who walked ahead of it on the top it was
    /// never stopped, so nothing was ever asked, and everybody up there could
    /// strike it for good; the review of 2026-12-23.)
    fn met_something(&mut self, terrain: &crate::world::terrain::Terrain, goal: Vec3f) -> bool {
        if !self.cut_off && !self.held_lately() && self.hunting() {
            self.cut_off = self.cut_off_from(terrain, goal);
        }
        self.cut_off
    }

    /// How a walk of its own ends that it takes in its head, from here to
    /// somebody who stays at `goal`: by the very steps it takes (`Feet::step`),
    /// round whatever those get it round, till they have brought it within its
    /// reach of them, or its clock has run out on the way (`stuck_too_long`).
    /// `feet` are the feet it sets out on (`feet_in_its_head`): where it
    /// stands, the way it is going along a wall, the doorway it is making
    /// for, and what a shut door is to it on that walk. `clock`: one is
    /// running as it sets out, with so many ticks left, and not only from the
    /// first step that is held on the way.
    ///
    /// So what it says of a way is what it would do on it. (The way was looked
    /// at in three lanes, on the line and beside it, and where one led round a
    /// rock to the left and the mob slid round it to the right, into a nook or
    /// to the edge of a cliff, it ran at somebody it never got to as at anybody:
    /// one in such a place and one on top of a rock, taking turns, could strike
    /// it for good, and there are such places all over the zone; 2026-12-23.)
    fn own_walk(
        &self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
        mut feet: Feet,
        clock: Option<u32>,
    ) -> Walk {
        const TICK: f32 = crate::world::TICK_DT.as_millis() as f32 / 1000.0;
        const CLEAN: u32 = (crate::world::STUCK_CLEAN_SECS / TICK) as u32;
        /// What a clock has left that starts with its second of grace used.
        const PATIENCE: u32 =
            ((crate::world::MOB_STUCK_SECS - crate::world::EVADE_GRACE_SECS) / TICK) as u32;
        /// The longest walk it takes, forty seconds.
        const LONGEST: u32 = (40.0 / TICK) as u32;
        /// It turns about, or looks for another way, where it stands; held
        /// there for more steps than that takes, it is held for good.
        const TURNING: u32 = 4;
        /// How often it looks whether the rest is bare ground, in steps; and
        /// how far off that everything has to stand, metres, past the body's
        /// own edge.
        const BARE_EVERY: u32 = 12;
        const WELL_OFF: f32 = 0.05;
        let (reach, step) = (self.melee_range(), self.pace() * TICK);
        let doors = feet.doors;
        // Its clock, once a step was held: the ticks it has left, and how far
        // off the goal was when it started. (`clock`: it sets out with one
        // running, which has that many ticks left; one at least, since a tick
        // is taken off it before it is asked whether any are left.)
        let mut clock: Option<(u32, f32)> =
            clock.map(|ticks| (ticks.max(1), self.pos.distance_to(goal)));
        let (mut free_for, mut stood_for, mut by_ground) = (0, 0, false);
        // Something solid has turned it aside or held it on the way: where the
        // ground stops it after that, the two keep it out together (a wall
        // that ends at a cliff, a rock on a neck of land, a fence whose end
        // leads round to a face). However far it ran free between them: it
        // would not have come to that ground but for the solid.
        let mut touched = feet.detour.is_some();
        // Where it was held and looked for a way, and the one it took.
        let mut turned_at: Vec<(Vec3f, (f32, f32))> = Vec::new();
        for k in 0..LONGEST {
            let from = feet.at;
            if from.distance_to(goal) <= reach {
                return Walk::There;
            }
            // Nothing stands anywhere on the rest of it: only the ground is
            // left to ask.
            if k % BARE_EVERY == 0
                && (feet.detour.is_none() && feet.through.is_none())
                && (clock.is_none() && !by_ground)
                && terrain
                    .obstacles()
                    .run_clear(P2::of(from), P2::of(goal), BODY_RADIUS + WELL_OFF)
            {
                match feet.bare_walk(terrain, goal, step, reach, LONGEST - k) {
                    Walk::There => return Walk::There,
                    ends => by_ground = ends == Walk::ByGround,
                }
                break;
            }
            // (A step on the way to a doorway is held, as its feet's is:
            // `step_on`.)
            let by_door = feet.through.is_some();
            let went = feet.step(terrain, goal, step);
            // (And the step that brings it through is progress.)
            let came_through = by_door && feet.through.is_none();
            by_ground |= went.by_ground;
            touched |= went.met || feet.detour.is_some() || by_door;
            touched |= went.stride != Stride::Clear && !went.by_ground;
            // Held where it was held before, and off the same way again: it
            // goes round and round, or to and fro, till its clock runs out.
            if let Some(way) = feet.detour.filter(|_| went.chose) {
                let again = |(at, was): &(Vec3f, (f32, f32))| {
                    at.distance_to(from) < 0.01 && was.0 * way.0 + was.1 * way.1 > 0.999
                };
                if turned_at.iter().any(again) {
                    break;
                }
                turned_at.push((from, way));
            }
            let left = feet.at.distance_to(goal);
            if came_through
                || clock.is_some_and(|(_, first)| left <= first - crate::world::STUCK_PROGRESS_M)
            {
                clock = None;
            }
            // A second of running free ends it, where there is anything to end.
            let free = went.stride == Stride::Clear
                && (!by_door || came_through)
                && (clock.is_some() || by_ground)
                && terrain.obstacles().run_clear_at(
                    P2::of(from),
                    P2::of(goal),
                    BODY_RADIUS,
                    doors.seen(Span::on_foot(from.y)),
                );
            free_for = if free { free_for + 1 } else { 0 };
            if free_for >= CLEAN {
                (clock, by_ground) = (None, false);
            }
            if went.stride == Stride::Held || (by_door && !came_through) {
                clock.get_or_insert((PATIENCE, left));
            }
            stood_for = if feet.at.distance_to(from) > 0.0 {
                0
            } else {
                stood_for + 1
            };
            if let Some((ticks, _)) = clock.as_mut() {
                *ticks -= 1;
                if *ticks == 0 || stood_for > TURNING {
                    break;
                }
            }
        }
        if by_ground && !touched {
            Walk::ByGround
        } else {
            Walk::BySolids
        }
    }

    /// Whether solids end its own walk before it gets to `goal` (`own_walk`),
    /// with or without the ground after them. The ground alone is not asked
    /// about here (`cut_off_from` is where, and says of whom: a mob comes to
    /// a shore or a cliff's foot as it comes to anybody, and is held there).
    /// What it saw is good for a while (`Look`).
    fn way_shut(&mut self, terrain: &crate::world::terrain::Terrain, goal: Vec3f) -> bool {
        if !self.hunting() {
            return false;
        }
        let mut look = self.look_at(terrain, goal);
        look.ticks += 1;
        self.look = Some(look);
        look.ends == Walk::BySolids
    }

    /// Whether something keeps it from somebody at `at`: no straight walk ends
    /// within reach of them, the ground heeded (`Terrain::walk_reaches`), or
    /// its own does not. Asked about whoever it is turning off (`turn_to`).
    pub(crate) fn kept_from(&self, terrain: &crate::world::terrain::Terrain, at: Vec3f) -> bool {
        !terrain.walk_reaches(self.pos, at, self.melee_range(), true)
            || self.look_at(terrain, at).ends != Walk::There
    }

    /// How its own walk to somebody at `goal` ends: as it last saw, where that
    /// is still good.
    fn look_at(&self, terrain: &crate::world::terrain::Terrain, goal: Vec3f) -> Look {
        let (doors, pace) = (terrain.obstacles().door_moves(), self.pace());
        self.look
            .filter(|look| look.good_for(goal, doors, pace))
            .unwrap_or_else(|| Look {
                to: goal,
                ends: self.own_walk(terrain, goal, self.feet_in_its_head(goal), None),
                ticks: 0,
                doors,
                pace,
            })
    }

    /// Where one step of `step` metres toward `goal` takes this entity from
    /// `at`, with nothing remembered of any step before it: for the soaks'
    /// map of where a mob can get to (`fuzzing/keep_away.rs`).
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn step_from(
        &mut self,
        terrain: &crate::world::terrain::Terrain,
        at: Vec3f,
        goal: Vec3f,
        step: f32,
    ) -> Vec3f {
        self.pos = at;
        self.let_go();
        self.detour = None;
        (self.shuns, self.through, self.came_through) = (None, None, false);
        let _ = self.step_on(terrain, goal, step);
        self.pos
    }

    /// What its walk goes by besides where it stands: the way it has set off
    /// along something, the doorway it is making for, the doors that are wall
    /// to it, and its pace. For the soaks, which send another the same way
    /// (`set_off_as`).
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn on_its_way(&self) -> OnItsWay {
        OnItsWay {
            detour: self.detour,
            through: self.through,
            shuns: self.shuns,
            pace: self.pace(),
        }
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn set_off_as(&mut self, way: OnItsWay) {
        (self.detour, self.through, self.shuns) = (way.detour, way.through, way.shuns);
        self.mob.speed = way.pace;
    }

    /// Whether a door that is wall to its steps toward somebody at `goal`
    /// (`shuns`) stands open with this entity in its doorway: free as the
    /// doors stand, and inside a solid as its own steps are taken. Never (the
    /// soaks hold it): such a leaf puts it out of the doorway in one step.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn walled_in_a_doorway(
        &self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
    ) -> bool {
        let obstacles = terrain.obstacles();
        let (here, as_they_stand) = (P2::of(self.pos), Span::on_foot(self.pos.y));
        obstacles.is_free_at(here, BODY_RADIUS, as_they_stand)
            && !obstacles.is_free_at(here, BODY_RADIUS, self.doors(goal).walked(as_they_stand))
    }

    /// Where a land creature found in swimming depth at `from` is set down:
    /// the first ground out of swimming depth on the straight line to its
    /// `home` (a lake is closed by its banks and nothing has its home in one,
    /// so the line crosses a shore), stood there as every placement stands a
    /// body (`Obstacles::place`: clear of solids, on the ground). `home`
    /// itself when the line finds no such ground.
    fn ashore(terrain: &crate::world::terrain::Terrain, from: Vec3f, home: Vec3f) -> Vec3f {
        /// How far apart the line is looked at, metres, and how many times at
        /// most (the zone is 4 km across).
        const PROBE_M: f32 = 1.0;
        const PROBES: u32 = 4096;
        let dist = from.xz_distance_to(home);
        if dist.is_finite() && dist > 0.0 {
            for i in 1..=((dist / PROBE_M).ceil() as u32).min(PROBES) {
                let t = (i as f32 * PROBE_M / dist).min(1.0);
                let at = Vec3f {
                    x: from.x + (home.x - from.x) * t,
                    y: from.y,
                    z: from.z + (home.z - from.z) * t,
                };
                if terrain.float_height(at.x, at.z).is_none() {
                    let placed = terrain.obstacles().place(terrain, at);
                    if terrain.float_height(placed.x, placed.z).is_none() {
                        return placed;
                    }
                }
            }
        }
        terrain.obstacles().place(terrain, home)
    }

    /// Whether it was kept from whoever it is after (`kept_from`), now that it
    /// is about to turn off them: it could not have got to them by walking on.
    /// They are `at`; gone (dead, feigning it, ported, out of the world), they
    /// are where they stood in its last tick after them (`target_at`).
    fn kept_off(&self, at: Option<Vec3f>, terrain: &crate::world::terrain::Terrain) -> bool {
        at.or(self.target_at)
            .is_some_and(|at| self.kept_from(terrain, at))
    }

    /// It turns on `goal`, `dist` away (the threat switch, a target gone or
    /// given up on).
    ///
    /// Turned off somebody it was `kept` from, it is no nearer to a fight for
    /// it. Its clock goes with it, with what it has used of its second and the
    /// time to give up begun again; one that had met nothing yet has its clock
    /// begin now. (Put aside, it left the mob open all the way back to a wall
    /// it had just been held at, as often as two out of its reach drew it off
    /// each other; the keep-away soak, 2026-12-23. Not begun, it left one open
    /// for good that they turned each time before it had reached either of
    /// them; the review of that day.)
    ///
    /// Turned off somebody it could have got to, it has only bumped something
    /// on the way there, which is nothing to whoever it turns on. (Their clock
    /// it was, and every tree on the way to them counted against it: two
    /// people on open ground in a wood could not strike the mob that ran
    /// after them; the same review.)
    fn turn_to(&mut self, goal: Option<EntityId>, dist: f32, kept: bool, now: Instant) {
        // The way round something is the way to one place, and so is what it
        // sees of that; and a route leads to whoever it was asked for.
        (self.detour, self.look) = (None, None);
        self.route.stop();
        if !kept {
            self.put_clock_aside(now);
            return;
        }
        let (clock, carry) = (self.stuck, self.held_carry.take());
        self.stuck = Some(StuckClock {
            since: back(
                now,
                clock.map_or(carry.map_or(0.0, |c| c.used), |c| c.grace_used(now)),
            ),
            goal,
            start_dist: dist,
            last_refused: clock
                .map(|c| c.last_refused)
                .or(carry.and_then(|c| c.last_refused))
                .unwrap_or(now),
        });
        self.drawn_off = true;
    }

    /// The stuck clock after a step toward `goal`, now `dist` away, was tried
    /// (`StuckClock`): put aside by coming `STUCK_PROGRESS_M` closer, ended by
    /// a second of clear steps, started by a held step (and by being turned
    /// off somebody it was kept from: `turn_to`). A glance does not start it,
    /// and while it runs is no clear step. True once it has run
    /// `MOB_STUCK_SECS`.
    fn stuck_too_long(
        &mut self,
        stride: Stride,
        goal: Option<EntityId>,
        dist: f32,
        now: Instant,
    ) -> bool {
        let age = |at: Instant| now.duration_since(at).as_secs_f32();
        if self
            .held_carry
            .is_some_and(|carry| age(carry.aside) >= crate::world::MOB_STUCK_SECS)
        {
            // Not held again since: that hold is over.
            self.let_go();
        }
        if self.stuck.is_some_and(|c| c.goal != goal) {
            // A pet's, which goes between its owner and what it is sent at. (A
            // mob's has been turned already.)
            self.turn_to(goal, dist, false, now);
        }
        if !self.cut_off
            && self
                .stuck
                .is_some_and(|c| dist <= c.start_dist - crate::world::STUCK_PROGRESS_M)
        {
            // (Toward a goal it is cut off from a smaller distance is the
            // goal's doing: walking the top, swimming along the shore.)
            self.put_clock_aside(now);
        }
        if std::mem::take(&mut self.came_through) {
            // Through the doorway its own walk gets it to them by: that far
            // on its way, however far off they still are. What it used of
            // its second stays used.
            self.put_clock_aside(now);
        }
        match stride {
            Stride::Held => {
                self.clean_since = None;
                if let Some(c) = self.stuck.as_mut() {
                    c.last_refused = now;
                } else {
                    // What the last clock used of its second is used.
                    let used = self.held_carry.take().map_or(0.0, |carry| carry.used);
                    self.stuck = Some(StuckClock {
                        since: back(now, used),
                        goal,
                        start_dist: dist,
                        last_refused: now,
                    });
                }
            }
            // Something is still in its way: a run through a wood. There is
            // always another tree on the line to somebody running, and a mob
            // that had bumped one evaded, when a glance was held against it,
            // for as long as it ran free between the rest.
            Stride::Glance => self.clean_since = None,
            Stride::Clear => {
                if self.held_lately() {
                    let since = *self.clean_since.get_or_insert(now);
                    if age(since) >= crate::world::STUCK_CLEAN_SECS {
                        self.let_go();
                    }
                }
            }
        }
        self.stuck
            .is_some_and(|c| age(c.since) >= crate::world::MOB_STUCK_SECS)
    }

    /// The present attacker with the most threat on this mob within its
    /// leash, if any: who it turns on when nothing else has its attention.
    fn best_hater_within_leash(&self, targets: &[(EntityId, Vec3f)]) -> Option<EntityId> {
        let mut best: Option<(EntityId, f32)> = None;
        for (&id, &threat) in &self.threat {
            if threat <= 0.0 {
                continue;
            }
            let Some((_, pos)) = targets.iter().find(|(t, _)| *t == id) else {
                continue;
            };
            if self.pos.distance_to(*pos) > self.leash_range() {
                continue;
            }
            match best {
                None => best = Some((id, threat)),
                Some((_, b)) if threat > b => best = Some((id, threat)),
                _ => {}
            }
        }
        best.map(|(id, _)| id)
    }

    /// How far from itself a mob keeps chasing, and how far out it will
    /// turn on something that hits it. Never below `MIN_LEASH_RANGE` for a
    /// mob that aggros at all, so nothing in spell reach is out of its reach.
    pub fn leash_range(&self) -> f32 {
        let configured = self.mob.leash.unwrap_or(self.mob.aggro * 2.0);
        if self.mob.aggro > 0.0 {
            configured.max(super::MIN_LEASH_RANGE)
        } else {
            configured
        }
    }

    pub fn melee_range(&self) -> f32 {
        self.mob.melee_range.unwrap_or(1.8)
    }

    pub fn attack_interval(&self) -> f32 {
        let base = self.mob.attack_interval.unwrap_or(2.5);
        // Attack slow adds fractional delay; haste divides it out. Pet
        // attack pacing is server-driven (unlike players, who pace their
        // swings locally), so a pet's Haste buff actually speeds it up here.
        let slow_mult = 1.0 + self.attack_slow_factor();
        base * slow_mult / (1.0 + self.haste_total())
    }

    /// Track 13 — sum of active Haste buff amounts (0.0 if none).
    fn haste_total(&self) -> f32 {
        self.active_buffs
            .iter()
            .filter_map(|b| match b.effect {
                BuffEffect::Haste { amount } => Some(amount),
                _ => None,
            })
            .sum()
    }

    /// Track 13 — base move speed scaled by the highest active Speed buff
    /// (Spirit of Wolf). 1.0× for enemies and unbuffed pets.
    pub fn move_speed(&self) -> f32 {
        let mut mult = 1.0_f32;
        for b in &self.active_buffs {
            if let BuffEffect::Speed { mult: m } = b.effect {
                if m > mult {
                    mult = m;
                }
            }
        }
        self.enraged_speed() * mult
    }

    /// Track 13 — melee swing damage: `mob.dmg` plus the STR buff bonus
    /// (current STR over the unbuffed baseline, `/5` like the player
    /// formula in `combat::calc_swing`). Unbuffed entities — every world
    /// enemy, and any pet with no stat buff — return `mob.dmg` unchanged.
    /// Floored at 1.
    pub fn melee_swing_damage(&self) -> i32 {
        let str_bonus = (self.stats.strength - self.base_stats.strength) / 5;
        let base = (self.mob.dmg + str_bonus).max(1);
        match self.enrage {
            Some(e) => ((base as f32) * e.damage_mult).round().max(1.0) as i32,
            None => base,
        }
    }

    /// Move speed including a named mob's enrage bonus.
    ///
    /// Every movement path must read speed through this. `move_speed()` below
    /// is consulted only by pet AI, while world mobs read their speed directly
    /// in chase and leash — so a multiplier applied in `move_speed()` alone
    /// would silently do nothing to the very creatures enrage is for.
    fn enraged_speed(&self) -> f32 {
        match self.enrage {
            Some(e) => self.mob.speed * e.speed_mult,
            None => self.mob.speed,
        }
    }

    /// Its speed after somebody, metres a second: enraged, and snared.
    fn pace(&self) -> f32 {
        self.enraged_speed() * (1.0 - self.snare_factor())
    }

    /// Apply a named-mob definition at spawn: stat multipliers, level and
    /// display name. Enrage is armed here but does not fire until HP crosses
    /// the threshold. Scales whatever template the mob spawned from, so a
    /// tagged camp mob becomes a bigger version of itself.
    pub fn apply_named(&mut self, named: &crate::world::named::NamedMob) {
        self.mob.name = named.full_name();
        self.mob.level = named.level;
        self.mob.hp *= named.hp_mult;
        self.hp = self.mob.hp;
        self.max_hp = self.mob.hp;
        self.mob.dmg = ((self.mob.dmg as f32) * named.damage_mult).round().max(1.0) as i32;
    }

    /// Fire enrage if this is a named mob that enrages, it has not already
    /// fired, and HP has crossed the threshold. Returns true on the tick it
    /// fires so the caller can log it.
    ///
    /// Checked once per AI tick rather than at each damage site: enemy HP is
    /// reduced in six separate places with no shared helper, and the AI sweep
    /// is downstream of all of them in the same tick.
    pub fn maybe_enrage(&mut self, named: &crate::world::named::NamedMob) -> bool {
        if self.enrage.is_some() || !named.enrages() || self.max_hp <= 0.0 {
            return false;
        }
        if self.hp / self.max_hp > named.enrage_threshold {
            return false;
        }
        self.enrage = Some(EnrageState {
            damage_mult: named.enrage_damage_mult,
            speed_mult: named.enrage_speed_mult,
        });
        true
    }

    /// Tick all active CC durations down by `dt`. Call once per AI tick
    /// before the state machine.
    pub fn tick_cc(&mut self, dt: f32) {
        self.active_cc.retain_mut(|cc| {
            cc.remaining -= dt;
            cc.remaining > 0.0
        });
    }

    /// Apply a CC effect, replacing any existing instance of the same kind
    /// (re-cast refreshes duration rather than stacking).
    pub fn apply_cc(&mut self, cc: ActiveCc) {
        // One attack slow at a time, strongest wins (user call 2026-10-05): a
        // weaker or equal slow never replaces a stronger one that still
        // holds. Every other kind replaces its own kind as before.
        if let CcKind::AttackSlow { factor_pct } = cc.kind {
            if self.attack_slow_pct() > factor_pct {
                return;
            }
        }
        let kind_disc = std::mem::discriminant(&cc.kind);
        self.active_cc
            .retain(|c| std::mem::discriminant(&c.kind) != kind_disc);
        self.active_cc.push(cc);
    }

    /// The attack slow holding this entity, as the percentage the spell
    /// data carries (0 when none). The pre-flight reads it to refuse a
    /// weaker slow before any cost.
    pub fn attack_slow_pct(&self) -> u8 {
        self.active_cc
            .iter()
            .filter_map(|c| match c.kind {
                CcKind::AttackSlow { factor_pct } => Some(factor_pct),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// Clear all mez effects (called when the enemy takes damage).
    pub fn clear_mez(&mut self) {
        self.active_cc.retain(|c| !matches!(c.kind, CcKind::Mez));
    }

    /// Put a DoT on this entity, replacing an earlier one of the same spell
    /// (a re-cast refreshes, never stacks). A DoT breaks mez like any damage.
    pub fn apply_dot(&mut self, mut dot: ActiveDot) {
        // A mob walking home takes no DoT: it heals and forgets at the door
        // and, idle there, cannot acquire a caster beyond its leash, so a
        // DoT landed on the walk would pay for a kill with no fight.
        if matches!(self.state, EnemyState::Leash) {
            return;
        }
        dot.ticks_left = (dot.remaining / super::DOT_TICK_SECS).floor().max(0.0) as u32;
        dot.tick_acc = 0.0;
        self.active_dots.retain(|d| d.name != dot.name);
        self.active_dots.push(dot);
        self.clear_mez();
    }

    /// Advance every DoT by `dt`, dealing a tick of `dps x DOT_TICK_SECS`
    /// whenever one's accumulator crosses the tick length, and dropping the
    /// ones whose ticks are all dealt. Returns the ticks dealt, for the
    /// caller to fan, credit and, on a kill, reward. Damage comes in whole
    /// ticks only: a duration that is not a multiple of the tick length
    /// deals its floor and the remainder is never dealt.
    pub fn tick_dots(&mut self, dt: f32) -> Vec<DotTick> {
        let mut ticks = Vec::new();
        if self.active_dots.is_empty() || !self.is_alive() {
            return ticks;
        }
        let tick_len = super::DOT_TICK_SECS;
        for dot in self.active_dots.iter_mut() {
            dot.remaining -= dt;
            dot.tick_acc += dt;
            if dot.tick_acc >= tick_len && dot.ticks_left > 0 {
                dot.tick_acc -= tick_len;
                dot.ticks_left -= 1;
                let amount = (dot.dps * tick_len).round().max(0.0) as i32;
                if amount > 0 {
                    ticks.push(DotTick {
                        name: dot.name.clone(),
                        caster: dot.caster,
                        amount,
                        dmg_type: dot.dmg_type,
                    });
                }
            }
        }
        self.active_dots.retain(|d| d.ticks_left > 0);
        if !ticks.is_empty() {
            self.clear_mez();
        }
        ticks
    }

    /// Every DoT this caster has on the entity ends: they died, ported or
    /// logged out, so nothing they left behind keeps paying them.
    pub fn clear_dots_from(&mut self, caster: EntityId) {
        self.active_dots.retain(|d| d.caster != caster);
    }

    /// Everything on this entity that a target frame shows, as the
    /// BuffSnapshot pairs (name, seconds left): its buffs, its DoTs, and its
    /// crowd control under plain labels. The AI sweep fans it whenever it is
    /// no longer what the clients count down to (`status_moved`).
    pub fn status_pairs(&self) -> Vec<(String, f32)> {
        let mut pairs = super::buffs::snapshot_pairs(&self.active_buffs);
        for d in &self.active_dots {
            pairs.push((d.name.clone(), d.remaining.max(0.0)));
        }
        for cc in &self.active_cc {
            let label = match cc.kind {
                CcKind::Mez => "Mesmerized",
                CcKind::Root => "Rooted",
                CcKind::Snare { .. } => "Snared",
                CcKind::AttackSlow { .. } => "Slowed",
                CcKind::Stun => "Stunned",
            };
            pairs.push((label.to_string(), cc.remaining.max(0.0)));
        }
        pairs
    }

    /// Whether the effects on this entity are others than were last told, with
    /// the time since taken off each (the clients count them down themselves):
    /// one is new, has ended, or was cast again. Notes them as told if so.
    ///
    /// Told once a second for each effect until 2026-12-31, whole lists of
    /// them: ten pets with everything on them sent everybody in the square
    /// fifteen kilobytes a second for ten minutes, and nobody had to touch a
    /// key.
    pub fn status_moved(&mut self, now: Instant) -> bool {
        let on = self.status_pairs();
        let same = match &self.status_told {
            None => on.is_empty(),
            Some((told, at)) => {
                let gone = now.saturating_duration_since(*at).as_secs_f32();
                told.len() == on.len()
                    && told.iter().zip(&on).all(|((was, had), (is, has))| {
                        // One that has no end reads the same for good.
                        let for_good = had == has && *has >= super::buffs::FOR_GOOD_SECS;
                        was == is && (for_good || (had - gone - has).abs() < 1.0)
                    })
            }
        };
        if !same {
            self.status_told = Some((on, now));
        }
        !same
    }

    pub fn is_mezzed(&self) -> bool {
        self.active_cc.iter().any(|c| matches!(c.kind, CcKind::Mez))
    }

    pub fn is_rooted(&self) -> bool {
        self.active_cc
            .iter()
            .any(|c| matches!(c.kind, CcKind::Root))
    }

    pub fn is_stunned(&self) -> bool {
        self.active_cc
            .iter()
            .any(|c| matches!(c.kind, CcKind::Stun))
    }

    /// Speed multiplier from snare (0.0 = full speed, 0.5 = half speed).
    fn snare_factor(&self) -> f32 {
        self.active_cc
            .iter()
            .filter_map(|c| {
                if let CcKind::Snare { factor_pct } = c.kind {
                    Some(factor_pct as f32 / 100.0)
                } else {
                    None
                }
            })
            .fold(0.0_f32, f32::max)
    }

    /// Extra attack-interval fraction from attack-slow effects.
    fn attack_slow_factor(&self) -> f32 {
        self.active_cc
            .iter()
            .filter_map(|c| {
                if let CcKind::AttackSlow { factor_pct } = c.kind {
                    Some(factor_pct as f32 / 100.0)
                } else {
                    None
                }
            })
            .fold(0.0_f32, f32::max)
    }

    /// Whether this tick should fan a Position for the entity: it moved or
    /// turned since the last send, has never been sent, or the keepalive
    /// gap has elapsed. The change-or-keepalive gate `regen.rs` uses for
    /// resources, applied to position.
    pub fn position_broadcast_due(&self, now: Instant) -> bool {
        let Some(sent_at) = self.last_bcast_at else {
            return true;
        };
        self.pos.sub(self.last_bcast_pos).length() > MOVED_EPSILON
            || (self.yaw - self.last_bcast_yaw).abs() > YAW_EPSILON
            || now.duration_since(sent_at) >= crate::world::ENEMY_POSITION_KEEPALIVE
    }

    /// Record a Position fan-out. Call BEFORE building the message: it
    /// advances the sequence the client orders on and snapshots the pos /
    /// yaw that go out, so the next `position_broadcast_due` compares
    /// against what the client actually has.
    pub fn mark_position_broadcast(&mut self, now: Instant) {
        self.seq = self.seq.wrapping_add(1);
        self.last_bcast_pos = self.pos;
        self.last_bcast_yaw = self.yaw;
        self.last_bcast_at = Some(now);
    }

    /// Drive one AI tick. Mutates state / target / pos / last_attack_at;
    /// returns the events the tick loop should fan out (target switch,
    /// melee swing). The caller is responsible
    /// for owning `targets` (a snapshot of aggro-able entity positions —
    /// players plus alive pets — for this tick; we don't borrow connections
    /// across the entity loop) and `enemy_targets` (pet targets — alive
    /// non-pet enemies, used by pet AI to chase its inherited target).
    ///
    /// Caster kiting and healer flee are not wired here; the starter zone
    /// has no caster or healer mobs (all 9 archetypes are melee). When
    /// those land, branch here on `mob.spell_damage > 0` and
    /// `mob.healer_flee_hp > 0.0`.
    ///
    /// `hidden` names the players a Hide holds: an idle mob's proximity scan
    /// passes over them (a mob already provoked still finds them through its
    /// threat table, and the first swing ends the hide anyway).
    ///
    /// `terrain` is the ground (the height model): every step a mob or pet
    /// takes ends standing on it, and an idle mob notices only what it can
    /// see across it.
    pub fn tick_ai(
        &mut self,
        targets: &[(EntityId, Vec3f)],
        enemy_targets: &[(EntityId, Vec3f, bool)],
        hidden: &[EntityId],
        dt: f32,
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) -> AiEvents {
        self.tick_cc(dt);
        let prev_target = self.target;
        let mut events = AiEvents::default();
        // Mez and stun skip the entire state machine (mob stands frozen); a
        // mob that is held stays held (`frozen`).
        if self.is_mezzed() || self.is_stunned() {
            self.frozen(targets, now, terrain);
        } else if self.is_pet() {
            // Track 11 — pets run a distinct state machine. They follow
            // their owner by default and inherit attack targets from the
            // owner's last melee/spell hit (set by the tick loop before
            // this AI pass runs).
            self.tick_pet_ai(targets, enemy_targets, dt, now, &mut events, terrain);
        } else {
            match self.state {
                EnemyState::Idle => self.tick_idle(targets, hidden, now, terrain),
                EnemyState::Chase => self.tick_chase(targets, dt, now, terrain),
                EnemyState::Attack => self.tick_attack(targets, dt, now, &mut events, terrain),
                EnemyState::Leash => events.healed_home = self.tick_leash(dt, now, terrain),
                EnemyState::Dead => {}
            }
        }
        // Healed on its route (`route::HEALS_AFTER`): told as a heal at home is.
        if self.route.take_healed() {
            events.healed_home = true;
        }
        if self.target != prev_target {
            events.target_changed = Some(self.target);
        }
        if let Some(at) = self.target.and_then(|id| target_pos(targets, id)) {
            self.target_at = Some(at);
        }
        events
    }

    /// Track 11 — pet AI. Follow owner unless owner has acquired an
    /// enemy target recently (set externally by the tick loop into
    /// `self.target`); in that case, chase + melee the target until
    /// it dies or moves out of leash.
    ///
    /// The pet's `spawn_pos` is reused as a "home" reference but
    /// follow doesn't leash to it (pets follow their owner across
    /// the world). Leash transitions are skipped entirely; pets only
    /// despawn when their owner disconnects (handled in the
    /// transport disconnect arm).
    fn tick_pet_ai(
        &mut self,
        targets: &[(EntityId, Vec3f)],
        enemy_targets: &[(EntityId, Vec3f, bool)],
        dt: f32,
        now: Instant,
        events: &mut AiEvents,
        terrain: &crate::world::terrain::Terrain,
    ) {
        const PET_FOLLOW_DISTANCE: f32 = 3.0;
        // Floors this far apart in height are two (the town's storeys stand
        // 2.8 m apart or more).
        const PET_SAME_FLOOR: f32 = 2.0;
        let Some(owner_id) = self.owner else {
            // Pet with no owner — pathological state, do nothing.
            return;
        };
        // Track 15.3 — SIT drops any current target and stands still
        // before anything else runs. The inheritance pre-pass (tick/enemy_ai.rs)
        // already skips non-Follow stances, but a pre-existing target
        // (commanded or inherited before stance change) still needs
        // clearing here.
        if self.stance == PetStance::Sit {
            if self.target.is_some() {
                self.target = None;
            }
            return;
        }
        let owner_pos_opt = target_pos(targets, owner_id);
        let target_info: Option<(EntityId, Vec3f, bool)> = self.target.and_then(|tid| {
            enemy_targets
                .iter()
                .find(|(id, _, _)| *id == tid)
                .map(|(id, pos, alive)| (*id, *pos, *alive))
        });
        // If we have a live target, engage it; otherwise follow owner
        // (Follow stance) or hold position (Guard stance).
        match target_info {
            Some((target_id, target_pos, true)) => {
                let dist = self.pos.distance_to(target_pos);
                let melee = self.melee_range();
                if dist <= melee {
                    // In melee range — swing on cadence.
                    self.let_go();
                    self.face_toward(target_pos);
                    let due = match self.last_attack_at {
                        None => true,
                        Some(t) => now.duration_since(t).as_secs_f32() >= self.attack_interval(),
                    };
                    if due {
                        self.last_attack_at = Some(now);
                        events.hit = Some(HitIntent {
                            target: target_id,
                            amount: self.melee_swing_damage(),
                        });
                    }
                } else if !self.is_rooted() {
                    let snare = self.snare_factor();
                    let step = self.move_speed() * (1.0 - snare) * dt;
                    self.face_toward(target_pos);
                    let stride = self.step_on(terrain, target_pos, step);
                    let dist = self.pos.distance_to(target_pos);
                    if self.stuck_too_long(stride, Some(target_id), dist, now) {
                        // A target it cannot reach (above a face): drop it.
                        // The follow branch takes over, and the inheritance
                        // pre-pass may hand it back to try again.
                        self.target = None;
                        self.let_go();
                    }
                }
            }
            _ => {
                // Drop dead/missing target.
                if target_info.is_some() {
                    self.target = None;
                }
                // Track 15.3 — Guard stance pins the pet at its
                // current position. No follow; just stand here until
                // commanded otherwise or the inheritance/damage path
                // re-targets us.
                if self.stance == PetStance::Guard {
                    self.let_go();
                    return;
                }
                let Some(owner_pos) = owner_pos_opt else {
                    // Owner offline — stand still (cleanup runs on
                    // disconnect, so this is short-lived).
                    return;
                };
                // The follow distance is on the ground (XZ), and the pet's own
                // height is held to the floor under its owner, never to the
                // owner: one standing under a GM in flight has arrived, where a
                // 3D distance never shrank below the height and the stuck clock
                // warped it to where it already stood every MOB_STUCK_SECS. With
                // its owner upstairs one in the room below has not.
                let beside_owner = Vec3f {
                    y: terrain
                        .float_height(owner_pos.x, owner_pos.z)
                        .unwrap_or(f32::NEG_INFINITY)
                        .max(terrain.support_vec(owner_pos, 0.0).y),
                    ..owner_pos
                };
                let same_floor = (self.pos.y - beside_owner.y).abs() < PET_SAME_FLOOR;
                let near = self.pos.xz_distance_to(owner_pos) <= PET_FOLLOW_DISTANCE;
                let arrived = near && same_floor;
                if !arrived && !self.is_rooted() {
                    let snare = self.snare_factor();
                    let step = self.move_speed() * (1.0 - snare) * dt;
                    self.face_toward(owner_pos);
                    let mut stride = self.step_on(terrain, owner_pos, step);
                    if near {
                        // Under its owner's feet, or over their head, it walks
                        // about and comes no nearer.
                        stride = Stride::Held;
                    }
                    let dist = self.pos.xz_distance_to(owner_pos);
                    if self.stuck_too_long(stride, Some(owner_id), dist, now) {
                        // An owner it cannot reach (on a ledge, a storey up): EQ's
                        // pets warp to their owner. Only to where the owner is.
                        self.pos = beside_owner;
                        self.let_go();
                    }
                } else {
                    self.let_go();
                }
            }
        }
    }

    fn tick_idle(
        &mut self,
        targets: &[(EntityId, Vec3f)],
        hidden: &[EntityId],
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) {
        if let Some((id, _)) =
            nearest_target_within(self.pos, targets, self.mob.aggro, hidden, terrain)
        {
            self.target = Some(id);
            self.transition(EnemyState::Chase, now);
            return;
        }
        // Being attacked IS aggro (playtest 2026-09-22): every damage path
        // already writes the attacker into `threat`, but idle mobs never read
        // it, so a ranged attacker outside the aggro radius could farm a mob
        // that stood still taking it — exploit-shaped, not just wrong-feeling.
        // Acquire the highest-threat attacker still present, but only within
        // leash range: tick_chase drops any target past leash_range() on its
        // first tick, so acquiring beyond it would flap Idle -> Chase -> Leash
        // forever instead of fighting.
        if let Some(id) = self.best_hater_within_leash(targets) {
            self.target = Some(id);
            self.transition(EnemyState::Chase, now);
            return;
        }
        // Whoever is left on its list is out of its leash or out of the world,
        // and is forgotten, as one it has chased that far is. (Somebody who
        // had put it to sleep and walked on was on it for good, though it
        // would never come for them: hunted, when they came to board a
        // vehicle, and answering for it whoever killed it in the end.) What
        // they did to it stays written down until it is home: that is kill
        // credit.
        self.threat.clear();
        // Nor does one stand there wounded with nobody to answer for it, to be
        // killed in as many sittings as somebody likes: it goes home, where a
        // mob is healed. (Not a dummy that answers nobody.)
        if self.hp < self.max_hp && self.leash_range() > 0.0 {
            self.transition(EnemyState::Leash, now);
        }
    }

    fn tick_chase(
        &mut self,
        targets: &[(EntityId, Vec3f)],
        dt: f32,
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) {
        self.maybe_switch_target_by_threat(targets, now, terrain);
        let Some(target_id) = self.target else {
            self.next_hater_or_home(targets, None, now, terrain);
            return;
        };
        let Some(target_pos) = target_pos(targets, target_id) else {
            // Target left the world, died or is no longer a target.
            self.next_hater_or_home(targets, None, now, terrain);
            return;
        };
        let dist = self.pos.distance_to(target_pos);
        if dist > self.leash_range() {
            // Out past the leash: forget its hate, so the threat switch
            // cannot hand it straight back, but keep its damage (`aggro`),
            // which is kill credit.
            self.threat.remove(&target_id);
            self.next_hater_or_home(targets, Some(target_pos), now, terrain);
            return;
        }
        if dist <= self.melee_range() {
            self.transition(EnemyState::Attack, now);
            return;
        }
        // Root and snare block / slow movement. Rooted is not stuck: a mob
        // rooted in the open takes its blows as it does anywhere, and the
        // root is not held against it.
        if self.is_rooted() {
            self.held_still(target_id, Some(target_pos), targets, now, terrain);
            return;
        }
        // On a route over the map (entity/route.rs): the steps of it that it
        // has the pace for, held all the way.
        if self.on_route(target_id, target_pos, targets, dt, now, terrain) {
            return;
        }
        let step = self.pace() * dt;
        self.face_toward(target_pos);
        let stride = self.step_on(terrain, target_pos, step);
        let dist = self.pos.distance_to(target_pos);
        if self.stuck_too_long(stride, Some(target_id), dist, now) {
            self.give_up_on(target_id, targets, now, terrain);
        } else if stride == Stride::Held {
            // Held, and perhaps with no way of its own: the map is asked for
            // one (answered after this tick's sweep; held meanwhile).
            self.wants_route(terrain, target_id, target_pos, now);
        }
    }

    /// A tick in which a mob is stunned or mezzed. It does nothing; but one that is
    /// after somebody out of its reach is as held as it was (`held_still`).
    fn frozen(
        &mut self,
        targets: &[(EntityId, Vec3f)],
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) {
        let Some(target_id) = self.target.filter(|_| !self.is_pet()) else {
            return;
        };
        let at = target_pos(targets, target_id);
        let out_of_reach = match self.state {
            EnemyState::Chase => true,
            // (`tick_attack`'s own bound.)
            EnemyState::Attack => {
                at.is_none_or(|at| self.pos.distance_to(at) > self.melee_range() * STRIKES_WITHIN)
            }
            _ => false,
        };
        if out_of_reach {
            self.held_still(target_id, at, targets, now, terrain);
        }
    }

    /// A tick of a chase in which the mob can take no step after its target,
    /// who is `at` (`None` when they are gone, dead or out of the world): it
    /// is rooted, stunned or mezzed. One that was held when that took it is no
    /// nearer to its target for it. Its clock runs on, it evades, and it gives
    /// up in its time. (Cleared by it, the clock was fifteen seconds of blows
    /// from the top of a crate for a root, with a new second at the end of
    /// them; left to go stale, two and a half for every stun.)
    ///
    /// That holds in every tick its target is where it cannot get to them, of
    /// whoever it is after by now: no step of its own will say so. In a tick
    /// it could get to them, or had only bumped a tree, the clock is put
    /// aside, and a mob rooted in the open takes its blows there as it does
    /// anywhere.
    fn held_still(
        &mut self,
        target_id: EntityId,
        at: Option<Vec3f>,
        targets: &[(EntityId, Vec3f)],
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) {
        // (Under what its target stands on, or on a floor over them, it is held
        // as it is, as a walking one is.)
        let under_it = at.is_some_and(|at| {
            self.under_its_perch(terrain, at) || self.over_their_head(terrain, at)
        });
        if !under_it && !self.held_lately() {
            return;
        }
        if let Some(carry) = self.held_carry.as_mut() {
            // What was used stays used through it.
            carry.aside = now;
        }
        // And standing is not running free: the second of that which lets go
        // of it begins again when it runs again. (It ran on through a root,
        // and one step before it and one after were a new second of
        // everybody's blows; the way-round soak, 2026-12-29.)
        self.clean_since = None;
        let Some(at) = at else {
            // Nobody to ask about: as it was.
            if let Some(c) = self.stuck.as_mut().filter(|_| self.cut_off) {
                c.last_refused = now;
            }
            return;
        };
        // (One on a route is there because no walk of its own gets it to them,
        // the ground between them heeded whether or not that has stopped it
        // yet: rooted in the middle of its way round a pond it is as held as
        // it was, until its own walk would get it there.)
        self.cut_off = under_it
            || self.cut_off_from(terrain, at)
            || self.way_shut(terrain, at)
            || self.route.leads_it_to(target_id) && self.kept_from(terrain, at);
        if !self.cut_off {
            self.put_clock_aside(now);
            return;
        }
        // As a step that was held is.
        let dist = self.pos.distance_to(at);
        if self.stuck_too_long(Stride::Held, Some(target_id), dist, now) {
            self.give_up_on(target_id, targets, now, terrain);
        }
    }

    /// Whether this entity is under what holds `goal` up out of its reach:
    /// something hangs over its own head, lower than the top the goal stands
    /// on (a bridge it has walked under, the roof of a house it is inside).
    /// Nowhere it can walk under there brings such a goal within its reach.
    ///
    /// The top is the one under the goal's feet however far under: somebody
    /// hopping on a bridge is over the bridge all the same. It has to be out
    /// of reach of the ground beneath it too: somebody on a crate up a hill is
    /// got at by walking up the hill, whatever hangs over the way there. And a
    /// goal on the ground itself is on no top, however high the ground.
    fn under_its_perch(&self, terrain: &crate::world::terrain::Terrain, goal: Vec3f) -> bool {
        /// A top this far over the feet is still what they stand on.
        const ON_IT: f32 = 0.05;
        let reach = self.melee_range();
        // (A level chase, which nearly every chase is, looks nothing up.)
        if goal.y + ON_IT - self.pos.y <= reach {
            return false;
        }
        let obstacles = terrain.obstacles();
        let Some(perch) = obstacles.stand_top(P2::of(goal), goal.y + ON_IT) else {
            return false;
        };
        perch - self.pos.y > reach
            && perch - terrain.ground(goal.x, goal.z) > reach
            && obstacles
                .ceiling(P2::of(self.pos), BODY_RADIUS, self.pos.y + BODY_HEIGHT)
                .is_some_and(|underside| underside < perch)
    }

    /// The other way up: whether the floor this entity is on is over
    /// the head of somebody at `goal`, out of its reach (a bridge they
    /// have gone under, the room below the one it is in), and its own walk
    /// ends up there. Its steps along such a floor are as free as any and stop
    /// at nothing, so nothing else would ask; one whose target walked to and
    /// fro underneath followed them overhead, open to everybody else's blows
    /// for as long as they kept it up (the way-round soak, 2026-12-29).
    ///
    /// One that walks off the edge and in after them, or down a stair that
    /// lies on its way, gets there, and is not held.
    fn over_their_head(&mut self, terrain: &crate::world::terrain::Terrain, goal: Vec3f) -> bool {
        // (A level chase, which nearly every chase is, looks nothing up.)
        self.pos.y - goal.y > self.melee_range()
            && terrain
                .obstacles()
                .ceiling(P2::of(goal), BODY_RADIUS, goal.y + BODY_HEIGHT)
                .is_some_and(|underside| underside < self.pos.y)
            && self.way_shut(terrain, goal)
    }

    /// Whether this entity is cut off from `goal`: no straight walk from
    /// here would bring it anywhere it could strike at them from, solids on
    /// the way apart (those it goes round). They stand on something too high
    /// or too wide to be struck at over its edge (a crate, a rock, a roof), or
    /// over the mob's head where the walk ends (a bridge, a roof on posts); or
    /// a face or swimming depth lies between them. A mob is a straight walker,
    /// so what a straight walk cannot do it does not do by itself: only the
    /// goal's moving changes the answer.
    ///
    /// Asked of a mob that has been held, or that something turns aside for the
    /// first time, never of one that runs free; and about the ground between
    /// them only of one that the ground has held (`held_by_ground`), or that
    /// has been drawn to and fro (`drawn_off`): hills, rivers and roofs lie
    /// between a mob and its target in half of all chases, and the walk that
    /// is refused in the end is the walk that says so.
    ///
    /// A pet is not asked about any of that, nor is a mob on its way home:
    /// whether their goal stands on something they would walk into is all.
    /// The pet swims, and one left behind is brought to its owner by its own
    /// clock; the mob is evading all the way.
    fn cut_off_from(&self, terrain: &crate::world::terrain::Terrain, goal: Vec3f) -> bool {
        if !self.hunting() {
            return !terrain.obstacles().is_free_at(
                P2::of(goal),
                BODY_RADIUS,
                Span::on_foot(self.pos.y),
            );
        }
        let heed_ground = self.held_by_ground || self.drawn_off;
        !terrain.walk_reaches(self.pos, goal, self.melee_range(), heed_ground)
    }

    /// Whether it is a mob after somebody: not one at home or on its way there,
    /// nor a pet, which goes by its stance and is `Idle` all its life.
    fn hunting(&self) -> bool {
        matches!(self.state, EnemyState::Chase | EnemyState::Attack)
    }

    /// EQ's rule: a mob that cannot reach its target (above a face, on a
    /// top) gives up on it. It forgets that one only and turns on the next
    /// attacker it has hate for; with none left it walks home, where
    /// `tick_leash` heals it to full.
    ///
    /// The one it turns on gets no second of grace: the mob has been held
    /// out of this fight once already. The clock is theirs from this tick
    /// (`turn_to`), with no gap in which neither is its goal and every blow
    /// lands: two on one rock, in one lake or behind one wall, each given up
    /// on in turn, had a tick each time to put the other back on its list. A
    /// second of clear steps toward somebody it can get to ends it, or
    /// reaching them.
    fn give_up_on(
        &mut self,
        target_id: EntityId,
        targets: &[(EntityId, Vec3f)],
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) {
        self.threat.remove(&target_id);
        self.aggro.remove(&target_id);
        let kept = self.kept_off(target_pos(targets, target_id), terrain);
        self.target = self.best_hater_within_leash(targets);
        let Some((next, at)) = self
            .target
            .and_then(|next| Some((next, target_pos(targets, next)?)))
        else {
            self.target = None;
            self.threat.clear();
            self.aggro.clear();
            self.transition(EnemyState::Leash, now);
            return;
        };
        self.turn_to(Some(next), self.pos.distance_to(at), kept, now);
    }

    fn tick_attack(
        &mut self,
        targets: &[(EntityId, Vec3f)],
        dt: f32,
        now: Instant,
        events: &mut AiEvents,
        terrain: &crate::world::terrain::Terrain,
    ) {
        self.maybe_switch_target_by_threat(targets, now, terrain);
        let Some(target_id) = self.target else {
            self.next_hater_or_home(targets, None, now, terrain);
            return;
        };
        let Some(target_pos) = target_pos(targets, target_id) else {
            self.next_hater_or_home(targets, None, now, terrain);
            return;
        };
        let dist = self.pos.distance_to(target_pos);
        // Tolerance multiplier matches the GDScript `melee_range * 1.2`
        // hysteresis: avoids flapping Chase↔Attack at the boundary.
        //
        // A mob takes the step into its attack in one tick and swings in the
        // next at the soonest, so somebody can touch its reach and be gone.
        // What held it out of their reach has not let go of it for that: only
        // the swing below lets go. (Coming within reach did. From a crate
        // 1.4 m high, a hop in and out of it every second was a new second of
        // everybody's blows each time, with never a swing back; the review of
        // 2026-12-23.)
        //
        // And it is after them again in this same tick: with a tick for each
        // turn, somebody in its reach for one and out of it for the next had
        // a mob beside them that neither stepped nor swung nor was held.
        if dist > self.melee_range() * STRIKES_WITHIN {
            self.transition(EnemyState::Chase, now);
            self.tick_chase(targets, dt, now, terrain);
            return;
        }
        self.face_toward(target_pos);
        let due = match self.last_attack_at {
            None => true,
            Some(t) => now.duration_since(t).as_secs_f32() >= self.attack_interval(),
        };
        if due {
            self.last_attack_at = Some(now);
            self.let_go();
            events.hit = Some(HitIntent {
                target: target_id,
                amount: self.melee_swing_damage(),
            });
        }
    }

    /// Its target is gone (dead, ported, out of the world, or past its
    /// leash): EQ's hate list. It turns on the present attacker with the most
    /// hate within its leash and chases them; only with nobody left does it
    /// walk home (where `tick_leash` heals it). Before, it walked home with
    /// the rest of the group still on it, and since the evade (a mob walking
    /// home takes no damage) that walk would have healed it out from under
    /// them. `at` is where the one it loses is, if they are anywhere.
    fn next_hater_or_home(
        &mut self,
        targets: &[(EntityId, Vec3f)],
        at: Option<Vec3f>,
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) {
        let kept = self.kept_off(at, terrain);
        self.target = self.best_hater_within_leash(targets);
        let next = self
            .target
            .and_then(|next| Some((next, target_pos(targets, next)?)));
        if let Some((next, at)) = next {
            self.transition(EnemyState::Chase, now);
            self.turn_to(Some(next), self.pos.distance_to(at), kept, now);
        } else {
            self.target = None;
            self.transition(EnemyState::Leash, now);
        }
    }

    /// Walks a leashing mob home; true on the tick it arrives and heals.
    fn tick_leash(
        &mut self,
        dt: f32,
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) -> bool {
        let dist = self.pos.distance_to(self.spawn_pos);
        if dist < LEASH_HOME_TOLERANCE {
            self.hp = self.max_hp;
            // Track 12 Piece A2 — clear threat AND aggro on leash
            // home. Returning to spawn is a fight reset; existing
            // attackers shouldn't carry over residual threat into
            // the next engagement.
            self.threat.clear();
            self.aggro.clear();
            // A DoT cast on the way home would otherwise tick on an idle
            // mob that cannot acquire its caster (spell batch step 5).
            self.active_dots.clear();
            self.transition(EnemyState::Idle, now);
            return true;
        }
        let step = self.enraged_speed() * dt;
        self.face_toward(self.spawn_pos);
        let stride = self.step_on(terrain, self.spawn_pos, step);
        let dist = self.pos.distance_to(self.spawn_pos);
        if self.stuck_too_long(stride, None, dist, now) {
            // Home is up a face it came down: EQ's mobs warp home. The home
            // check next tick heals it and resets the fight.
            self.pos = terrain.support_vec(self.spawn_pos, 0.0);
            self.stuck = None;
        }
        false
    }

    /// Track 12 Piece A2 — pet-induced threat redirect. If any
    /// attacker in `threat` has accumulated damage >= the current
    /// target's by THREAT_SWITCH_MULT (1.3×), and that attacker is
    /// still in the targets slice (alive + visible), switch the
    /// enemy onto them. Skips when there's no current target. Skips
    /// when the highest threat IS the current target.
    fn maybe_switch_target_by_threat(
        &mut self,
        targets: &[(EntityId, Vec3f)],
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
    ) {
        const THREAT_SWITCH_MULT: f32 = 1.3;
        let Some(current) = self.target else { return };
        let current_threat = self.threat.get(&current).copied().unwrap_or(0.0);
        let mut best: Option<(EntityId, f32, Vec3f)> = None;
        for (&id, &threat) in &self.threat {
            if id == current {
                continue;
            }
            let Some(at) = target_pos(targets, id) else {
                continue;
            };
            if best.is_none_or(|(_, b, _)| threat > b) {
                best = Some((id, threat, at));
            }
        }
        if let Some((top_id, top_threat, at)) = best {
            if top_threat >= current_threat * THREAT_SWITCH_MULT && top_threat > 0.0 {
                let kept = self.kept_off(target_pos(targets, current), terrain);
                self.target = Some(top_id);
                self.turn_to(Some(top_id), self.pos.distance_to(at), kept, now);
            }
        }
    }

    // ── Wandering (roam.rs) ──────────────────────────────────────────────

    /// A wanderer's fight began here: where it stands becomes its home, the
    /// place it walks back to and heals at when the fight is over, and its
    /// walk is forgotten. So a leash is a short walk back to where it was
    /// roaming, not a trek to where it first appeared. Called when it picks a
    /// target while idle (its own scan, a packmate's fight, or a fight of its
    /// kind's that it takes up), never when a
    /// charm ends (`turn_on`): a home in town, where a charmer let it go,
    /// would put it at the vendors for good. Only ground on the roam map
    /// becomes home, so home is always somewhere it can walk on from.
    pub fn roam_fight_began(&mut self, map: &RoamMap) {
        let Some(roam) = self.roam else {
            return;
        };
        if map.roamable(self.pos.x, self.pos.z) {
            self.spawn_pos = self.pos;
        }
        self.roam = Some(roam.rested());
    }

    /// An idle creature takes up a fight that is not its own: its packmate's
    /// (`roam::pack_fight_to_join`) or one of its kind's
    /// (`assist::Fights::fight_to_join`). Either has checked that its own
    /// leash reaches the target (`tick_chase` drops one past it at once) and
    /// that the target is one a mob may notice. It takes that fight's target
    /// and its fight begins here: exactly what its own scan does when it
    /// notices somebody (`tick_idle`), and nothing more. No hate is written:
    /// whoever a pack or a camp merely came for has done nothing to it, and
    /// is on its mind only for as long as it is after them. (A pack's join
    /// wrote a token of hate until 2026-12-30.)
    ///
    /// From here on it is a creature that noticed its target for itself: it
    /// gets there by its own feet or it is held, evades and gives up (rule
    /// C5), and nothing of that is written here.
    pub fn help_kin(&mut self, target: EntityId, map: &RoamMap, now: Instant) {
        self.target = Some(target);
        self.roam_fight_began(map);
        self.transition(EnemyState::Chase, now);
    }

    /// One tick of a wanderer's walk, run after the AI step while it is still
    /// idle (so it has already looked for a target this tick, exactly as a
    /// standing mob does, and roaming is never the `Leash` state: a wanderer
    /// on its legs can be hit). It stands a while, picks a point in its
    /// region, ambles there, and stands again. `leader` is its pack leader's
    /// position when it is a follower; a follower keeps to its leader instead
    /// of picking legs of its own.
    ///
    /// Every step ends on the roam map (floors it can walk back from), so a
    /// wanderer never walks onto a face or down one; a step that would is not
    /// taken and the leg is dropped. Root holds it, snare slows it.
    pub fn tick_roam(
        &mut self,
        map: &RoamMap,
        leader: Option<Vec3f>,
        dt: f32,
        now: Instant,
        terrain: &crate::world::terrain::Terrain,
        rng: &mut impl rand::Rng,
    ) {
        let Some(mut walk) = self.roam else {
            return;
        };
        if self.is_pet() || self.state != EnemyState::Idle || self.is_mezzed() || self.is_stunned()
        {
            return;
        }
        // Idle off the roam map (within the metre a walk home stops short of
        // home, or where a charm ended beside it): step onto home itself,
        // which is on the map, so the walk below starts from ground it can
        // leave.
        if !map.roamable(self.pos.x, self.pos.z) {
            self.pos = terrain.support_vec(self.spawn_pos, 0.0);
            walk = walk.rested();
        }
        if self.is_rooted() {
            self.roam = Some(walk);
            return;
        }
        let run = self.enraged_speed() * (1.0 - self.snare_factor()) * dt;
        let amble = run * roam::ROAM_SPEED_MULT;

        if let Some(leader_pos) = leader {
            if walk.solo_until.is_none_or(|until| now >= until) {
                walk = walk.rested();
                let dist = self.pos.xz_distance_to(leader_pos);
                if dist > roam::PACK_FOLLOW_DISTANCE {
                    let step = if dist > roam::PACK_CATCHUP_DISTANCE {
                        run
                    } else {
                        amble
                    };
                    let to = self.pos.step_toward(leader_pos, step);
                    // Straight to the leader, unless that line cuts the town
                    // or the next step leaves the map: then it walks its own
                    // legs for a while and tries again.
                    if roam::segment_clears_town(
                        (self.pos.x, self.pos.z),
                        (leader_pos.x, leader_pos.z),
                    ) && self.roam_step(map, terrain, to)
                    {
                        self.face_toward(leader_pos);
                    } else {
                        walk.solo_until = Some(now + secs(roam::PACK_SOLO_SECS));
                    }
                }
                self.roam = Some(walk);
                return;
            }
        }

        if let Some(until) = walk.pause_until {
            if now < until {
                self.roam = Some(walk);
                return;
            }
            walk.pause_until = None;
        }
        let pause = |rng: &mut _| {
            Some(
                now + secs(rand::Rng::gen_range(
                    rng,
                    roam::ROAM_PAUSE_MIN..=roam::ROAM_PAUSE_MAX,
                )),
            )
        };
        let goal = match walk.goal {
            Some(goal) => goal,
            None => match roam::pick_leg(map, &walk.region, self.pos, rng) {
                Some(goal) => goal,
                None => {
                    walk.pause_until = pause(rng);
                    self.roam = Some(walk);
                    return;
                }
            },
        };
        let goal_pos = Vec3f {
            x: goal.0,
            y: self.pos.y,
            z: goal.1,
        };
        self.face_toward(goal_pos);
        let to = self.pos.step_toward(goal_pos, amble);
        if !self.roam_step(map, terrain, to) {
            // A face in the way. The same step would be refused next tick
            // too, so the leg is over now; no clock runs.
            walk.goal = None;
            walk.pause_until = pause(rng);
        } else if self.pos.xz_distance_to(goal_pos) < LEASH_HOME_TOLERANCE {
            walk.goal = None;
            walk.pause_until = pause(rng);
        } else {
            walk.goal = Some(goal);
        }
        self.roam = Some(walk);
    }

    /// One roam step to `to`, taken only onto the roam map (and never against
    /// the slope rule, which the map's floors satisfy anyway), and turned
    /// aside by what stands on the ground as any step is: an ambling animal
    /// slides round a trunk. Returns whether it moved; a step held to less
    /// than `DETOUR_BELOW` of its way (a wall, a rock square in front) does
    /// not, which ends the leg. A refusal here is not a player's and never
    /// counts on the `slope_refusals` health line.
    fn roam_step(
        &mut self,
        map: &RoamMap,
        terrain: &crate::world::terrain::Terrain,
        to: Vec3f,
    ) -> bool {
        let from = P2::of(self.pos);
        let r = terrain.obstacles().resolve_at(
            from,
            P2::of(to),
            BODY_RADIUS,
            Span::on_foot(self.pos.y),
        );
        let got = P2::new(r.x, r.z);
        if r.deflected && from.dist_to(got) < from.dist_to(P2::of(to)) * crate::world::DETOUR_BELOW
        {
            return false;
        }
        let to = Vec3f {
            x: got.x,
            y: to.y,
            z: got.z,
        };
        let footed = terrain.footing(self.pos, to);
        if !map.roamable(to.x, to.z)
            || !terrain.foot_step_ok(self.pos, to)
            || terrain.head_meets_underside(self.pos, footed)
        {
            return false;
        }
        self.pos = footed;
        true
    }

    fn face_toward(&mut self, target_pos: Vec3f) {
        let dx = target_pos.x - self.pos.x;
        let dz = target_pos.z - self.pos.z;
        // Skip nearly-coincident points to avoid yaw flutter at the threshold.
        if dx * dx + dz * dz < 0.0001 {
            return;
        }
        self.yaw = dx.atan2(dz);
    }
}

/// What a creature's walk goes by (`Entity::on_its_way`).
#[cfg(any(test, feature = "fuzzing"))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct OnItsWay {
    detour: Option<(f32, f32)>,
    through: Option<(Through, Vec3f)>,
    shuns: Option<(ShutDoors, Vec3f)>,
    pace: f32,
}

/// How a mob's own walk ends (`Entity::own_walk`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Walk {
    /// Within its reach of whoever it is to.
    There,
    /// Short of that, and the ground alone stopped it: a face, or swimming
    /// depth, with nothing solid met on the way there.
    ByGround,
    /// Short of that, and solids keep it out: those it could not get round,
    /// or that it met on its way to where the ground stopped it (a wall that
    /// ends at a cliff).
    BySolids,
}

/// What a mob saw of its own walk to somebody (`Entity::own_walk`): where they
/// were, how it ends, the ticks since, how the doors stood
/// (`Obstacles::door_moves`), and at what pace it walks.
///
/// Of somebody who stays where they are it is good for a while: the mob walks
/// as it saw itself walk. That it does not get there is good for a few ticks
/// more of somebody who moves; that it does is good for none. (It was, and
/// whoever came out into the open for a tick and was gone again had as many
/// more ticks of blows for it, each time; the keep-away soak, 2026-12-23.) And
/// once a door has moved, or it is snared or no longer snared, it is good for
/// nobody: a door shut again was still open to it for two seconds, and a walk
/// that comes in at a door at half its pace may miss it at the whole of it
/// (the way-round soak, 2026-12-29).
#[derive(Debug, Clone, Copy)]
pub struct Look {
    to: Vec3f,
    ends: Walk,
    ticks: u8,
    doors: u32,
    pace: f32,
}

impl Look {
    fn good_for(&self, goal: Vec3f, doors: u32, pace: f32) -> bool {
        const MOVED: u8 = 8;
        const STANDING: u8 = 40;
        (self.doors, self.pace) == (doors, pace)
            && (self.ticks < MOVED && self.ends != Walk::There
                || self.ticks < STANDING && self.to.distance_to(goal) < 1e-3)
    }
}

/// A walker's feet, and the way they are going along something that held them
/// (`Entity::detour`): what a mob or pet takes its steps with, and a mob the
/// walks it takes in its head (`Entity::own_walk`).
#[derive(Debug, Clone, Copy)]
struct Feet {
    at: Vec3f,
    detour: Option<(f32, f32)>,
    /// A pet's: it swims where a land creature stops.
    swims: bool,
    doors: Doors,
    /// The doorway they are making for, if any.
    through: Option<Through>,
}

/// A doorway a walker makes for: it lines up before the door, square to it,
/// and goes straight through to as far beyond it. However whoever it is after
/// stands to the doorway: a run at somebody a few steps to one side of it
/// indoors meets the wall beside the door, and the door is never found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Through {
    pub door: u16,
    /// The middle of the shut leaf, on the ground plane.
    mid: P2,
    /// The way through it from the side the walker came from, a unit step.
    way: (f32, f32),
    /// How far from the middle it lines up, and how far beyond it it is
    /// through: half the leaf, the body's radius, and `DOORWAY_CLEAR_M`.
    off: f32,
    /// It has come to the place before the door.
    lined_up: bool,
}

impl Through {
    fn before(&self) -> P2 {
        P2::new(
            self.mid.x - self.way.0 * self.off,
            self.mid.z - self.way.1 * self.off,
        )
    }

    fn beyond(&self) -> P2 {
        P2::new(
            self.mid.x + self.way.0 * self.off,
            self.mid.z + self.way.1 * self.off,
        )
    }

    /// How far `p` is through it, from the middle of the leaf.
    fn along(&self, p: P2) -> f32 {
        (p.x - self.mid.x) * self.way.0 + (p.z - self.mid.z) * self.way.1
    }

    /// The same doorway gone through the other way.
    fn turned(self) -> Self {
        Through {
            way: (-self.way.0, -self.way.1),
            lined_up: false,
            ..self
        }
    }

    /// The same doorway gone through toward `p`'s side of the door.
    fn toward(self, p: P2) -> Self {
        if self.along(p) < 0.0 {
            self.turned()
        } else {
            self
        }
    }
}

/// What a shut door is to a walker's feet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doors {
    /// Wall, as to an animal.
    Wall,
    /// One it opens (`MobTemplate::opens_doors`): it looks for its way as if
    /// they all stood open, so along a wall a shut door is where the wall
    /// ends, and held at one it asks for it to be opened (`Went::door`). All
    /// but the ones it has found lead it nowhere, or has gone through
    /// (`Entity::shuns`), which are wall to it, open or shut.
    Opens(ShutDoors),
    /// As good as open: the walk such a one takes in its head
    /// (`Entity::own_walk`), where it has opened every door it came to but
    /// those. (No door has a lock yet. One that does is wall to whoever has
    /// no key, on this walk as to its feet: the walk would pass a door the
    /// feet never do.)
    Open(ShutDoors),
}

impl Doors {
    /// What such a one's doors are to the walk it takes in its head.
    fn in_its_head(self) -> Self {
        match self {
            Doors::Wall => Doors::Wall,
            Doors::Opens(but) | Doors::Open(but) => Doors::Open(but),
        }
    }

    /// `span` as its steps are taken.
    fn walked(self, span: Span) -> Span {
        match self {
            Doors::Wall => span,
            Doors::Opens(but) => span.walled_by(but),
            Doors::Open(but) => span.past_doors_but(but),
        }
    }

    /// `span` as it looks for its way.
    fn seen(self, span: Span) -> Span {
        match self {
            Doors::Wall => span,
            Doors::Opens(but) | Doors::Open(but) => span.past_doors_but(but),
        }
    }

    /// The doors that are wall to one that opens doors on foot; `None` for
    /// one that opens none, or has them all open.
    fn opens_but(self) -> Option<ShutDoors> {
        match self {
            Doors::Opens(but) => Some(but),
            Doors::Wall | Doors::Open(_) => None,
        }
    }

    /// The doors that are wall to it.
    fn shut(self) -> ShutDoors {
        match self {
            Doors::Wall => ShutDoors::NONE,
            Doors::Opens(but) | Doors::Open(but) => but,
        }
    }

    /// The same, with `door` one more of those.
    fn shunning(self, door: u16) -> Self {
        match self {
            Doors::Wall => Doors::Wall,
            Doors::Opens(but) => Doors::Opens(but.with(door)),
            Doors::Open(but) => Doors::Open(but.with(door)),
        }
    }
}

/// A step shorter than this share of a whole one: the goal is (nearly)
/// straight over them or under them, and no step gets them any closer.
const STRAIGHT_UP: f32 = 0.05;

/// How a step of theirs went.
#[derive(Debug, Clone, Copy)]
struct Went {
    stride: Stride,
    /// Something on the ground turned them aside, or they slid off the side of
    /// a top.
    met: bool,
    /// The ground itself refused it: a face, or swimming depth.
    by_ground: bool,
    /// They were held, and picked the way to go on along what held them.
    chose: bool,
    /// They stand at a shut door they open, and ask for it.
    door: Option<u16>,
}

/// How near the point they were sent to a step of `feet_step` ends, metres,
/// to have come to it. Every step the route map is flooded by is asked this,
/// so it is one of the numbers the map's file is fingerprinted by
/// (`routes/file.rs`). It is never the bound today: a lattice step that
/// nothing turned is taken in three pieces at the most, each within
/// `DEFLECT_EPS` (a tenth of a millimetre) of where it aimed.
pub(crate) const STEP_ENDS_WITHIN: f32 = 1e-3;

/// One step of a land creature's own feet from `from` to `to`, a shut door
/// wall to them: where they stand after it, when they take it clean (nothing
/// turned them or held them, no door asked for) and it ends over `to`. What
/// the soaks and the tests hold the making of room to (every step of it is
/// one a creature's feet take, and take back), and what the route map is
/// flooded by (`routes/make.rs`).
pub(crate) fn feet_step(
    terrain: &crate::world::terrain::Terrain,
    from: Vec3f,
    to: Vec3f,
) -> Option<Vec3f> {
    let mut feet = Feet {
        at: from,
        detour: None,
        swims: false,
        doors: Doors::Wall,
        through: None,
    };
    let went = feet.step_to(terrain, to, from.xz_distance_to(to));
    let clean = went.stride == Stride::Clear && !went.met && went.door.is_none();
    (clean && feet.at.xz_distance_to(to) < STEP_ENDS_WITHIN).then_some(feet.at)
}

/// The shut door a step from `from` toward `to` is refused at: the one a
/// body meets within its own width ahead that way, which is how the feet
/// themselves name the door they stand at (`Feet::step_to`). `None` where no
/// shut door is that near: something else refused the step.
///
/// What a creature on a route asks to have opened (`entity/route.rs`). Its
/// steps there are lattice steps, a fifth of a metre: the first that meets a
/// shut leaf is only cut short by it (a glance, and the feet ask for a door
/// when they are held), and a leaf a hair off a row of the lattice refuses a
/// step onto a place the map does not count as in the doorway
/// (`Obstacles::leaf_meets` allows a body `FREE_SLACK`). So the door is asked
/// for by where it is, and not by how the step went or what the map's block
/// names.
pub(crate) fn feet_door(
    terrain: &crate::world::terrain::Terrain,
    from: Vec3f,
    to: Vec3f,
) -> Option<u16> {
    let (a, b) = (P2::of(from), P2::of(to));
    let want = a.dist_to(b);
    if !(want > 0.0) {
        return None;
    }
    let ahead = P2::new(
        a.x + (b.x - a.x) / want * BODY_RADIUS,
        a.z + (b.z - a.z) / want * BODY_RADIUS,
    );
    terrain
        .obstacles()
        .shut_door_between(a, ahead, BODY_RADIUS, Span::on_foot(from.y))
}

impl Feet {
    /// One step of `step` metres toward `goal`, or on through the doorway
    /// they are making for (`through`): to the place before its door, then
    /// straight through to the place beyond it, and on toward `goal` from
    /// there. A door gone through is wall to them from then on (`Doors`).
    fn step(&mut self, terrain: &crate::world::terrain::Terrain, goal: Vec3f, step: f32) -> Went {
        /// How near the place before a door is near enough, metres.
        const LINED_UP: f32 = 0.02;
        let Some(mut through) = self.through else {
            return self.step_to(terrain, goal, step);
        };
        let aim = if through.lined_up {
            through.beyond()
        } else {
            through.before()
        };
        let aim = Vec3f {
            x: aim.x,
            y: self.at.y,
            z: aim.z,
        };
        // Till they are lined up before it, that door is wall to them: the
        // place before it is one they get to without it. (Weighed from the
        // far side of a house, a walk in through its door and out again led
        // round the house as well as any, and they opened the door for it.)
        let doors = self.doors;
        if !through.lined_up {
            self.doors = doors.shunning(through.door);
        }
        let went = self.step_to(terrain, aim, step);
        self.doors = doors;
        let here = P2::of(self.at);
        if !through.lined_up && here.dist_to(through.before()) <= LINED_UP {
            through.lined_up = true;
            self.detour = None;
        }
        if through.lined_up && through.along(here) >= through.off - LINED_UP {
            // Through. It is a door they do not turn back to: the run at
            // whoever they are after may lead straight back in by it. (Come
            // out of a house to somebody round the side of it, it went back
            // in at the open door and gave up indoors.)
            self.through = None;
            self.detour = None;
            self.doors = self.doors.shunning(through.door);
        } else {
            self.through = Some(through);
        }
        went
    }

    /// The doorway of door `id`, gone through from the side of the leaf these
    /// feet stand on; `None` for no door, or one on another level. (Which
    /// side that is says little from round the corner of the house: whoever
    /// weighs a doorway weighs it both ways, `Through::turned`.)
    fn doorway_of(&self, terrain: &crate::world::terrain::Terrain, id: u16) -> Option<Through> {
        /// How far over or under their feet the foot of a door may be.
        const LEVEL: f32 = 1.0;
        let door = terrain.obstacles().door(id)?;
        if (door.middle.y - self.at.y).abs() > LEVEL {
            return None;
        }
        let mid = P2::new(door.middle.x, door.middle.z);
        let side = (self.at.x - mid.x) * door.through.x + (self.at.z - mid.z) * door.through.z;
        let turn = if side > 0.0 { -1.0 } else { 1.0 };
        Some(Through {
            door: id,
            mid,
            way: (door.through.x * turn, door.through.z * turn),
            off: door.thick + BODY_RADIUS + crate::world::DOORWAY_CLEAR_M,
            lined_up: false,
        })
    }

    /// The nearest doorway these feet might make for from where they stand on
    /// their way to `goal`, among the doors they have not found lead nowhere:
    /// one within `DOOR_FAR_M`, round a corner perhaps, gone through toward
    /// `goal`'s side. Looked for only by one that opens doors, and only when
    /// it is held: stopped, or walking along a wall.
    ///
    /// (A nearer one it had a clear run to was looked for as well on any step
    /// that something turned aside. With a door that changes a step asked for
    /// wherever the feet meet it (`step_to`), that changed nothing in 39,165
    /// ways on grounds with doors or in six hundred chases round a house, and
    /// it weighed doors on every glance off a corner in a street: taken out,
    /// 2026-12-23.)
    fn doorway_near(
        &self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
        went: &Went,
    ) -> Option<Through> {
        let shut = match self.doors {
            Doors::Wall => return None,
            Doors::Opens(shut) | Doors::Open(shut) => shut,
        };
        if went.door.is_some() || went.stride != Stride::Held || went.by_ground {
            return None;
        }
        let obstacles = terrain.obstacles();
        let here = P2::of(self.at);
        // (Never the door of a doorway they stand in: found to lead nowhere
        // it is wall to them, and they would be standing in it.)
        obstacles
            .doors_near(here, crate::world::DOOR_FAR_M)
            .filter(|(id, _)| {
                !shut.holds(*id) && !obstacles.leaf_meets(*id, here, here, self.at.y, BODY_RADIUS)
            })
            .filter_map(|(id, _)| self.doorway_of(terrain, id))
            .map(|through| (here.dist_to(through.mid), through))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, through)| through.toward(P2::of(goal)))
    }

    /// One step of `step` metres toward `goal`: turned aside by what stands on
    /// the ground exactly as a player's step is (`Obstacles::resolve`, the same
    /// body radius, so a mob fits wherever a player does), and refused up a
    /// face the slope rule forbids (the player's own rule, `Terrain::slope_ok`,
    /// which also refuses a diagonal onto a face).
    ///
    /// There is no pathfinder; this is what gets a mob round a wall. A step
    /// held to less than `DETOUR_BELOW` of its way (a wall square in front)
    /// is tried turned 45 and 90 degrees to each side, and the mob sets off
    /// along the wall the way that works (`detour`). It then keeps on that
    /// way, bending with the wall, until its run at the goal is clear for
    /// `DETOUR_LOOKAHEAD` metres, and only then turns for the goal again.
    /// Turning back the moment a step toward the goal slides is what a
    /// greedy walker does, and it never rounds a wall whose far side holds
    /// its target: the slide always leads back to the point nearest the
    /// target. A wall that ends in a corner sends it the other way.
    fn step_to(
        &mut self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
        step: f32,
    ) -> Went {
        // Sine and cosine of the two turns tried.
        const TURNS: [(f32, f32); 2] = [
            (
                std::f32::consts::FRAC_1_SQRT_2,
                std::f32::consts::FRAC_1_SQRT_2,
            ),
            (1.0, 0.0),
        ];
        let obstacles = terrain.obstacles();
        let to = self.at.step_toward(goal, step);
        let from = P2::of(self.at);
        let aim = P2::of(to);
        let want = from.dist_to(aim);
        let enough = want * crate::world::DETOUR_BELOW;
        // Mobs and pets step up onto what a walker steps onto and walk under
        // what a walker walks under (docs/design/standing_on_scenery.md);
        // they never jump, so a top a body reaches only by jumping holds
        // them below it (the stuck clock, the evade rule).
        let doors = self.doors;
        let span = doors.walked(Span::on_foot(self.at.y));
        let seen = doors.seen(span);
        let walk = |to: P2| {
            let r = obstacles.resolve_at(from, to, BODY_RADIUS, span);
            (P2::new(r.x, r.z), r.deflected)
        };
        // The shut door that turns a step toward `to` aside, which ends at
        // `got`, for one that opens doors: were it open the step would go on
        // and end somewhere else. (The walk in its head goes on there:
        // `Doors::Open`. Where the feet did not ask for that door they went
        // another way than the head, or to and fro before it, and a mob that
        // said it had a way never got there: 55 of 9,245 ways on grounds with
        // doors, 2026-12-23.)
        let turned_by_door = |to: P2, got: P2| -> Option<u16> {
            /// How far apart two ends are that are not the same end, metres.
            const APART: f32 = 0.01;
            doors.opens_but()?;
            let r = obstacles.resolve_at(from, to, BODY_RADIUS, seen);
            let open = P2::new(r.x, r.z);
            if from.dist_to(open) < enough || open.dist_to(got) <= APART {
                return None;
            }
            obstacles.shut_door_between(from, open, BODY_RADIUS, span)
        };
        let asks_for = |door: u16| Went {
            stride: Stride::Held,
            met: false,
            by_ground: false,
            chose: false,
            door: Some(door),
        };

        // Whether the next few metres straight to the goal are open.
        let way_on_is_clear = || {
            let left = from.dist_to(P2::of(goal));
            let look = left.min(crate::world::DETOUR_LOOKAHEAD);
            let ahead = if left > 0.0 {
                P2::new(
                    from.x + (goal.x - from.x) / left * look,
                    from.z + (goal.z - from.z) / left * look,
                )
            } else {
                from
            };
            obstacles.run_clear_at(from, ahead, BODY_RADIUS, seen)
        };

        // Walking along a wall: leave it once the way to the goal is open.
        if self.detour.is_some() && way_on_is_clear() {
            self.detour = None;
        }

        let mut end = from;
        let mut stride = Stride::Held;
        let (mut found, mut met, mut chose) = (false, false, false);
        if let Some((ax, az)) = self.detour {
            // On along the wall, bending with it.
            let along = P2::new(from.x + ax * want, from.z + az * want);
            let (got, _) = walk(along);
            let moved = from.dist_to(got);
            if let Some(door) = turned_by_door(along, got).filter(|_| want > 0.0) {
                // The wall has a door in it that is shut, where it would go
                // on another way were it open (in at the door, as the walk in
                // its head does), or could not go on at all: it stands at
                // the door, as below.
                return asks_for(door);
            } else if want > 0.0 && moved >= enough {
                self.detour = Some(((got.x - from.x) / moved, (got.z - from.z) / moved));
                end = got;
                found = true;
            } else {
                // The wall ended in a corner: look for a way afresh.
                self.detour = None;
            }
        }
        if !found {
            let (direct, deflected) = walk(aim);
            met = deflected;
            end = direct;
            if want < step * STRAIGHT_UP {
                // Its goal is (nearly) straight over or under it: under a
                // bridge or an arch its target stands on, it can get no
                // closer by any step. Held, so the stuck clock and the evade
                // rule hold it as they hold one below a face; before, such a
                // step was clear, and a mob stood under a player on a bridge
                // for good, open to anyone beside it (the mob soak's find,
                // 2026-12-12).
            } else if !deflected {
                stride = Stride::Clear;
            } else if let Some(door) = doors
                .opens_but()
                .and_then(|_| {
                    // As far ahead as its body is wide: the door it stands at,
                    // and none it might come to.
                    let ahead = P2::new(
                        from.x + (aim.x - from.x) / want * BODY_RADIUS,
                        from.z + (aim.z - from.z) / want * BODY_RADIUS,
                    );
                    obstacles.shut_door_between(from, ahead, BODY_RADIUS, span)
                })
                .filter(|_| from.dist_to(direct) < enough)
                .or_else(|| turned_by_door(aim, direct))
            {
                // Held at a shut door it can open, lined up with the doorway
                // or not (open, the door might hold it as well, a little to
                // one side: the walk in its head slides in from there, and
                // feet that asked for no door set off along the wall, 7 of
                // 39,165 ways). Or turned aside by one that, open, would have
                // let the step go where the walk in its head goes: slid along
                // it at a slant, or along the wall beside it and in at it.
                // (Met at a slant a wide door only turned it aside, and it
                // went by, came back along the wall and went by again until
                // it gave up.) It stands where it is until the door is opened
                // for it, the next tick: held, so a door that does not open is
                // one more thing that keeps it out. (Whether its way leads on
                // from there to whoever it is after is its owner's to weigh:
                // `Entity::step_on`.)
                return asks_for(door);
            } else if from.dist_to(direct) >= enough {
                stride = Stride::Glance;
            } else {
                // Held. To one side or the other, whichever moves; when both
                // do, the side whose way round is shorter (`scout_way_round`).
                let (dx, dz) = (aim.x - from.x, aim.z - from.z);
                let mut best: Option<(P2, f32)> = None;
                for side in [1.0f32, -1.0] {
                    for (sin, cos) in TURNS {
                        let s = sin * side;
                        let turned =
                            P2::new(from.x + dx * cos - dz * s, from.z + dx * s + dz * cos);
                        let (got, _) = walk(turned);
                        if from.dist_to(got) >= enough {
                            let cost = scout_way_round(obstacles, seen, from, got, P2::of(goal));
                            if best.is_none_or(|(_, b)| cost < b - 1e-3) {
                                best = Some((got, cost));
                            }
                            break;
                        }
                    }
                }
                if let Some((got, _)) = best {
                    let moved = from.dist_to(got);
                    self.detour = Some(((got.x - from.x) / moved, (got.z - from.z) / moved));
                    end = got;
                    chose = true;
                }
            }
        }
        let to = Vec3f {
            x: end.x,
            y: to.y,
            z: end.z,
        };
        // Water (world/water.rs): a land creature wades and does not swim.
        // A step into swimming depth is refused as a step up a face is, so
        // the stuck clock starts and the evade rule holds at a shore exactly
        // as it holds below a cliff: the water is an escape and never a
        // place to kill from. A pet is carried instead: it swims with its
        // owner, riding at the floating height.
        // On its footing there: the ground, or a top it stepped onto.
        let footed = terrain.footing(self.at, to);
        let on_a_top = terrain.deck_at(footed.x, footed.z, footed.y).is_some();
        if let Some(float) = terrain
            .float_height(to.x, to.z)
            .filter(|float| !(on_a_top && footed.y > *float))
        {
            if !self.swims {
                return self.refused(met, true);
            }
            self.at = Vec3f {
                x: to.x,
                y: float,
                z: to.z,
            };
            return Went {
                stride,
                met,
                by_ground: false,
                chose,
                door: None,
            };
        }
        if !terrain.foot_step_ok(self.at, to) {
            return self.refused(met, true);
        }
        if terrain.head_meets_underside(self.at, footed) {
            return self.refused(met, false);
        }
        // Off a top more than a step over the ground below it: the top it
        // leaves is a wall from down there, and the body's edge can still
        // overlap it (its middle has left the top, not all of it). It slides
        // clear by that overlap, with the push a step's pieces use, or the
        // step is held. Left overlapping, its next step began inside a solid
        // and was spent getting out by the placement search, which can carry
        // a body metres (the mob soak's find, 2026-12-12: 1.5 m in a tick,
        // round the far side of the deck it had stepped off).
        let mut footed = footed;
        let down = doors.walked(Span::on_foot(footed.y));
        if footed.y < self.at.y && !obstacles.is_free_at(P2::of(footed), BODY_RADIUS, down) {
            let out = obstacles.pushed_clear_at(P2::of(footed), BODY_RADIUS, down);
            let slid = terrain.footing(
                self.at,
                Vec3f {
                    x: out.x,
                    y: footed.y,
                    z: out.z,
                },
            );
            // The slide must leave the body further along its way than a
            // real step goes, or the step is not taken: a slide can push a
            // body back where it stood, or past it, beside a crate whose
            // top is a step over the spot with the ground falling away
            // toward it (a floor from here, a wall a stride on). Taken, the
            // step was judged clear and went nowhere, or round a loop of a
            // few ticks back to its start, so no stuck clock ever ran and
            // the mob stood there for good, neither giving up nor evading
            // (the mob fuzz's two finds, 2026-12-12). Its way is the wall's
            // while it walks along one, not the way to its goal: that lies
            // behind it at the end of a terrace it has followed a wall down,
            // and it went to and fro up there until it gave up (2026-12-23).
            let along = match self.detour {
                Some((ax, az)) => (out.x - from.x) * ax + (out.z - from.z) * az,
                None if want > 0.0 => {
                    ((out.x - from.x) * (aim.x - from.x) + (out.z - from.z) * (aim.z - from.z))
                        / want
                }
                None => 0.0,
            };
            let by_ground = !terrain.foot_step_ok(self.at, slid)
                || terrain
                    .float_height(slid.x, slid.z)
                    .is_some_and(|float| slid.y <= float + 0.05);
            if by_ground
                || along < enough
                || out.dist_to(P2::of(footed)) > BODY_RADIUS + FREE_SLACK
                || !obstacles.is_free_at(out, BODY_RADIUS, doors.walked(Span::on_foot(slid.y)))
                || terrain.head_meets_underside(self.at, slid)
            {
                return self.refused(met, by_ground);
            }
            footed = slid;
            met = true;
        }
        self.at = footed;
        Went {
            stride,
            met,
            by_ground: false,
            chose,
            door: None,
        }
    }

    /// A step that is not taken. Where they were walking along something, that
    /// ends here, in swimming depth, at a face or under something too low, as
    /// it does in a corner: they go back along it the other way. (A mob stood
    /// at that end until it gave up on somebody it could have walked to round
    /// the other one; the review of 2026-12-23.)
    fn refused(&mut self, met: bool, by_ground: bool) -> Went {
        self.detour = self.detour.map(|(x, z)| (-x, -z));
        Went {
            stride: Stride::Held,
            met,
            by_ground,
            chose: self.detour.is_some(),
            door: None,
        }
    }

    /// How the rest of a land creature's walk to `goal` ends where nothing
    /// stands anywhere on it (`Obstacles::run_clear`), in `most` steps at the
    /// most: those of `step` there, with only the ground left to ask.
    fn bare_walk(
        self,
        terrain: &crate::world::terrain::Terrain,
        goal: Vec3f,
        step: f32,
        reach: f32,
        most: u32,
    ) -> Walk {
        let mut at = self.at;
        // Asked once for the whole of it: most have no water near them.
        let wet = terrain.waters().near(
            (at.x + goal.x) * 0.5,
            (at.z + goal.z) * 0.5,
            at.xz_distance_to(goal) * 0.5 + step,
        );
        for _ in 0..most {
            if at.distance_to(goal) <= reach {
                return Walk::There;
            }
            let to = at.step_toward(goal, step);
            if at.xz_distance_to(to) < step * STRAIGHT_UP {
                break;
            }
            let deep = wet && terrain.float_height(to.x, to.z).is_some();
            if deep || !terrain.slope_ok(at, to) {
                return Walk::ByGround;
            }
            at = terrain.ground_vec(to);
        }
        Walk::BySolids
    }
}

/// How far it is to `goal` going along a wall from `from` by way of `first`
/// (one step along it): the walk along the wall to where the run at the goal
/// comes clear, plus the straight run from there. What a held mob compares
/// its two ways round by, so it takes the shorter. It looks
/// `DETOUR_SCOUT_M` along the wall; a way with no end in that distance, or
/// one that stops in a corner, costs more than any way that has one, and
/// between two such ways the one that ends nearer the goal costs less.
fn scout_way_round(
    obstacles: &crate::world::obstacles::Obstacles,
    span: Span,
    from: P2,
    first: P2,
    goal: P2,
) -> f32 {
    const STRIDE: f32 = 1.0;
    let mut walked = from.dist_to(first);
    if walked <= 0.0 {
        return f32::INFINITY;
    }
    let mut dir = ((first.x - from.x) / walked, (first.z - from.z) / walked);
    let mut p = first;
    while walked < crate::world::DETOUR_SCOUT_M {
        let left = p.dist_to(goal);
        let look = left.min(crate::world::DETOUR_LOOKAHEAD);
        let ahead = if left > 0.0 {
            P2::new(
                p.x + (goal.x - p.x) / left * look,
                p.z + (goal.z - p.z) / left * look,
            )
        } else {
            p
        };
        if obstacles.run_clear_at(p, ahead, BODY_RADIUS, span) {
            return walked + left;
        }
        let r = obstacles.resolve_at(
            p,
            P2::new(p.x + dir.0 * STRIDE, p.z + dir.1 * STRIDE),
            BODY_RADIUS,
            span,
        );
        let got = P2::new(r.x, r.z);
        let moved = p.dist_to(got);
        if moved < STRIDE * crate::world::DETOUR_BELOW {
            break;
        }
        dir = ((got.x - p.x) / moved, (got.z - p.z) / moved);
        walked += moved;
        p = got;
    }
    1_000_000.0 + p.dist_to(goal)
}

/// The nearest target inside `radius` that can be seen from `origin` across
/// the terrain (EQEmu's `CheckWillAggro`: an idle mob notices only what it has
/// line of sight to; once provoked, the threat table finds the attacker
/// without it), passing over the `hidden` ones.
fn nearest_target_within(
    origin: Vec3f,
    targets: &[(EntityId, Vec3f)],
    radius: f32,
    hidden: &[EntityId],
    terrain: &crate::world::terrain::Terrain,
) -> Option<(EntityId, f32)> {
    let mut best: Option<(EntityId, f32)> = None;
    for &(id, pos) in targets {
        if hidden.contains(&id) {
            continue;
        }
        let d = origin.distance_to(pos);
        if d > radius {
            continue;
        }
        if !terrain.can_see(origin, pos) {
            continue;
        }
        match best {
            None => best = Some((id, d)),
            Some((_, b)) if d < b => best = Some((id, d)),
            _ => {}
        }
    }
    best
}

fn target_pos(targets: &[(EntityId, Vec3f)], id: EntityId) -> Option<Vec3f> {
    targets.iter().find(|(p, _)| *p == id).map(|(_, pos)| *pos)
}

fn secs(s: f32) -> std::time::Duration {
    std::time::Duration::from_secs_f32(s)
}

/// How close to its spawn position a leashing mob must get before it counts
/// as home (and resets: full HP, threat and aggro cleared, back to Idle).
pub const LEASH_HOME_TOLERANCE: f32 = 1.0;

/// Monotonic enemy-id counter. Starts at `ENEMY_ID_BASE` and increments
/// for each spawn — never reused even after death, so a stale client
/// reference can be detected unambiguously. u64 wraparound at 2^64 is
/// not a practical concern.
static NEXT_ENEMY_ID: AtomicU64 = AtomicU64::new(ENEMY_ID_BASE);

pub fn mint_enemy_id() -> EntityId {
    NEXT_ENEMY_ID.fetch_add(1, Ordering::Relaxed)
}

/// Track 11 — monotonic pet-id counter, partitioned above bags. Same
/// never-reused semantics as enemy ids.
static NEXT_PET_ID: AtomicU64 = AtomicU64::new(PET_ID_BASE);

pub fn mint_pet_id() -> EntityId {
    NEXT_PET_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the AI tests stand a mob: the middle of an open, level plate of
    /// their own (`open_ground`), so no change to the zone moves them.
    const LEVEL: f32 = 10.0;
    fn middle() -> Vec3f {
        Vec3f {
            x: 0.0,
            y: LEVEL,
            z: 0.0,
        }
    }
    fn open_ground() -> &'static Terrain {
        static GROUND: std::sync::OnceLock<Terrain> = std::sync::OnceLock::new();
        GROUND.get_or_init(|| Terrain::flat(40, 20.0, LEVEL))
    }
    use protocol::world::IdKind;
    use std::time::Duration;

    fn template() -> MobTemplate {
        MobTemplate {
            name: "Test".into(),
            level: 1,
            hp: 50.0,
            dmg: 5,
            xp: 10,
            speed: 2.5,
            aggro: 10.0,
            leash: None,
            melee_range: None,
            attack_interval: None,
            named_id: None,
            faction: None,
            alignment: None,
            faction_hit: None,
            opens_doors: None,
            assist: None,
        }
    }

    fn named_template(id: &str) -> MobTemplate {
        MobTemplate {
            named_id: Some(id.into()),
            ..template()
        }
    }

    /// The clients count an effect down by themselves, so it is told when it
    /// lands, when it is cast again and when it ends, and not as it runs out.
    #[test]
    fn effects_are_told_when_they_change_and_not_as_they_run_out() {
        const DECAY_SECS: f32 = 18.0;
        let start = Instant::now();
        let after = |secs: u64| start + Duration::from_secs(secs);
        let decay = || ActiveDot {
            name: "Dark Decay".into(),
            caster: 1,
            dps: 1.0,
            dmg_type: protocol::world::DamageType::Physical,
            remaining: DECAY_SECS,
            tick_acc: 0.0,
            ticks_left: 0,
        };
        let mut e = idle_entity();
        assert!(!e.status_moved(start), "there is nothing on it");
        let shield =
            super::super::buffs::ActiveBuff::new_hot("Stone".into(), 1.0, f32::INFINITY, start);
        e.active_buffs.push(shield);
        e.apply_dot(decay());
        assert!(e.status_moved(start), "it has landed");
        for secs in 0..=16 {
            e.active_dots[0].remaining = DECAY_SECS - secs as f32;
            assert!(!e.status_moved(after(secs)), "{secs} s on");
        }
        e.apply_dot(decay());
        assert!(e.status_moved(after(16)), "cast again");
        assert!(!e.status_moved(after(16)), "and told");
        e.active_dots.clear();
        assert!(e.status_moved(after(17)), "it is over");
        assert!(!e.status_moved(after(9_000)), "what never ends stands");
        e.active_buffs.clear();
        assert!(e.status_moved(after(9_001)));
        assert!(
            !e.status_moved(after(9_002)),
            "there is nothing on it again"
        );
    }

    // ── Position broadcast gate ───────────────────────────────────────────

    fn idle_entity() -> Entity {
        Entity::from_spawn(
            0,
            Vec3f {
                x: 10.0,
                y: 0.0,
                z: 5.0,
            },
            template(),
            Instant::now(),
        )
    }

    #[test]
    fn position_broadcast_never_sent_is_due() {
        assert!(idle_entity().position_broadcast_due(Instant::now()));
    }

    #[test]
    fn position_broadcast_unchanged_inside_the_gap_is_not_due() {
        let mut e = idle_entity();
        let t0 = Instant::now();
        e.mark_position_broadcast(t0);
        assert!(!e.position_broadcast_due(t0 + Duration::from_millis(100)));
    }

    #[test]
    fn position_broadcast_after_moving_is_due() {
        let mut e = idle_entity();
        let t0 = Instant::now();
        e.mark_position_broadcast(t0);
        e.pos.x += 0.1;
        assert!(e.position_broadcast_due(t0 + Duration::from_millis(50)));
    }

    #[test]
    fn position_broadcast_after_turning_is_due() {
        let mut e = idle_entity();
        let t0 = Instant::now();
        e.mark_position_broadcast(t0);
        e.yaw += 0.5;
        assert!(e.position_broadcast_due(t0 + Duration::from_millis(50)));
    }

    #[test]
    fn position_broadcast_epsilon_nudge_is_not_a_move() {
        let mut e = idle_entity();
        let t0 = Instant::now();
        e.mark_position_broadcast(t0);
        e.pos.x += 0.001;
        assert!(!e.position_broadcast_due(t0 + Duration::from_millis(50)));
    }

    #[test]
    fn position_broadcast_keepalive_fires_after_the_gap() {
        let mut e = idle_entity();
        let t0 = Instant::now();
        e.mark_position_broadcast(t0);
        assert!(e.position_broadcast_due(t0 + crate::world::ENEMY_POSITION_KEEPALIVE));
    }

    #[test]
    fn mark_position_broadcast_advances_the_sequence_and_resets_the_gate() {
        let mut e = idle_entity();
        let t0 = Instant::now();
        e.pos.x += 1.0;
        let before = e.seq;
        e.mark_position_broadcast(t0);
        assert_eq!(e.seq, before + 1);
        assert!(!e.position_broadcast_due(t0 + Duration::from_millis(10)));
    }

    /// A tagged mob is scaled once, at the single spawn choke point, against
    /// whatever template it spawned from. Rotfang is hp x3.5, dmg x1.8, lvl 6.
    #[test]
    fn named_mob_is_scaled_at_spawn() {
        let e = Entity::from_spawn(0, Vec3f::ZERO, named_template("rotfang"), Instant::now());
        assert_eq!(
            e.mob.name, "Rotfang the Feared",
            "nameplate uses full_name()"
        );
        assert_eq!(e.mob.level, 6, "level is overridden, not multiplied");
        assert_eq!(e.max_hp, 50.0 * 3.5);
        assert_eq!(e.hp, e.max_hp, "spawns at full health");
        assert_eq!(e.mob.dmg, 9, "5 * 1.8 = 9");
        assert!(e.enrage.is_none(), "armed but not fired at spawn");
    }

    /// An untagged mob, or one with an unknown id, must behave exactly as
    /// before — this is the safety property that keeps every existing camp
    /// mob unchanged.
    #[test]
    fn untagged_and_unknown_mobs_are_untouched() {
        let now = Instant::now();
        let plain = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        assert_eq!(plain.mob.name, "Test");
        assert_eq!(plain.max_hp, 50.0);
        assert_eq!(plain.mob.dmg, 5);

        let bogus = Entity::from_spawn(0, Vec3f::ZERO, named_template("no_such_mob"), now);
        assert_eq!(bogus.mob.name, "Test", "unknown id falls back to ordinary");
        assert_eq!(bogus.max_hp, 50.0);
    }

    /// Enrage fires once, below the threshold, and then stays on. It boosts
    /// both damage and speed.
    #[test]
    fn enrage_fires_once_below_the_threshold_and_persists() {
        let named = crate::world::named::lookup("rotfang").expect("rotfang");
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, named_template("rotfang"), Instant::now());
        let calm_dmg = e.melee_swing_damage();
        let calm_speed = e.enraged_speed();

        // Above the 20% threshold: nothing happens.
        e.hp = e.max_hp * 0.5;
        assert!(!e.maybe_enrage(named));
        assert!(e.enrage.is_none());
        assert_eq!(e.melee_swing_damage(), calm_dmg);

        // Crossing it fires exactly once.
        e.hp = e.max_hp * 0.10;
        assert!(e.maybe_enrage(named), "should fire below 20%");
        assert!(!e.maybe_enrage(named), "must not re-fire");

        // And it is felt in both damage and speed.
        assert!(
            e.melee_swing_damage() > calm_dmg,
            "enraged damage {} should exceed calm {}",
            e.melee_swing_damage(),
            calm_dmg
        );
        assert!(
            e.enraged_speed() > calm_speed,
            "enraged speed should exceed calm"
        );

        // Healing back up does not calm it — enrage is a last stand.
        e.hp = e.max_hp;
        assert!(e.enrage.is_some(), "enrage must not wear off");
    }

    /// Sable has enrage disabled with threshold 0, and must never fire even
    /// at 1 HP.
    #[test]
    fn a_named_mob_with_enrage_disabled_never_fires() {
        let named = crate::world::named::lookup("sable").expect("sable");
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, named_template("sable"), Instant::now());
        e.hp = 1.0;
        assert!(!e.maybe_enrage(named));
        assert!(e.enrage.is_none());
    }

    #[test]
    fn melee_swing_is_mob_dmg_when_unbuffed() {
        let now = Instant::now();
        // World enemy: zero stats → delta 0 → exactly mob.dmg.
        let enemy = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        assert_eq!(enemy.melee_swing_damage(), template().dmg);
        // Pet: level-derived baseline, but unbuffed (stats == base_stats)
        // → still exactly mob.dmg, so no rebalance of existing pets.
        let pet = Entity::from_pet_summon(1, Vec3f::ZERO, template(), now);
        assert_eq!(pet.stats.strength, pet.base_stats.strength);
        assert_eq!(pet.melee_swing_damage(), template().dmg);
    }

    #[test]
    fn str_buff_adds_one_fifth_to_pet_melee() {
        let now = Instant::now();
        let mut pet = Entity::from_pet_summon(1, Vec3f::ZERO, template(), now);
        // +12 STR (a Strength buff) over the baseline → +2 melee dmg,
        // matching the player formula (str/5).
        pet.stats.strength += 12;
        assert_eq!(pet.melee_swing_damage(), template().dmg + 12 / 5);
    }

    #[test]
    fn minted_ids_are_partitioned_above_player_range() {
        let a = mint_enemy_id();
        let b = mint_enemy_id();
        assert_eq!(IdKind::of(a), IdKind::Enemy);
        assert!(b > a);
    }

    #[test]
    fn transition_updates_state_and_timestamp() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        assert_eq!(e.state, EnemyState::Idle);
        let later = now + std::time::Duration::from_millis(100);
        e.transition(EnemyState::Chase, later);
        assert_eq!(e.state, EnemyState::Chase);
        assert_eq!(e.state_entered_at, later);
    }

    #[test]
    fn transition_to_same_state_is_a_noop() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        let later = now + std::time::Duration::from_millis(100);
        e.transition(EnemyState::Idle, later);
        assert_eq!(e.state_entered_at, now, "state_entered_at must not refresh");
    }

    /// Track 11.4 — enemy targets pets as valid aggro candidates.
    /// When the targets slice contains only a pet id (no player), the
    /// enemy's tick_idle should still pick it up and transition to
    /// Chase. Verifies the rename from `players` to `targets` actually
    /// extended the aggro pool to pets.
    #[test]
    fn enemy_aggros_on_pet_when_no_player_nearby() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, middle(), template(), now);
        // Pet id sits in the dedicated partition; the value doesn't
        // matter for aggro logic (tick_idle picks by distance, not id).
        let pet_id = PET_ID_BASE + 17;
        let targets = vec![(
            pet_id,
            Vec3f {
                x: 2.0,
                y: LEVEL,
                z: 0.0,
            },
        )];
        let enemy_targets: Vec<(EntityId, Vec3f, bool)> = vec![];
        let _events = e.tick_ai(&targets, &enemy_targets, &[], 0.05, now, open_ground());
        assert_eq!(
            e.target,
            Some(pet_id),
            "enemy should aggro on nearest target regardless of id partition"
        );
        assert!(
            matches!(e.state, EnemyState::Chase),
            "transitioning Idle → Chase on acquisition"
        );
    }

    /// Playtest 2026-09-22 — being attacked IS aggro. An idle mob whose
    /// threat table names an attacker outside the aggro radius (a ranged
    /// attacker) must acquire them, as long as they are within leash range.
    #[test]
    fn idle_enemy_acquires_ranged_attacker_via_threat() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        let attacker: EntityId = 1;
        // Just past the aggro radius (template aggro is well under this),
        // inside leash (aggro * 2 by default).
        let pos = Vec3f {
            x: e.mob.aggro + 2.0,
            y: 0.0,
            z: 0.0,
        };
        assert!(pos.x <= e.leash_range(), "test setup: inside leash");
        e.threat.insert(attacker, 12.0);
        let targets = vec![(attacker, pos)];
        let enemy_targets: Vec<(EntityId, Vec3f, bool)> = vec![];
        let _ = e.tick_ai(&targets, &enemy_targets, &[], 0.05, now, open_ground());
        assert_eq!(e.target, Some(attacker), "damage must provoke the mob");
        assert!(matches!(e.state, EnemyState::Chase));
    }

    /// Hide (active skills, 2026-10-19): an idle mob's proximity scan passes
    /// over a hidden player, but its threat table still finds them (being
    /// attacked is aggro, hidden or not).
    #[test]
    fn an_idle_mob_does_not_notice_a_hidden_player_but_still_feels_a_hit() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        let rogue: EntityId = 7;
        let targets = vec![(
            rogue,
            Vec3f {
                x: 2.0,
                y: 0.0,
                z: 0.0,
            },
        )];
        let enemy_targets: Vec<(EntityId, Vec3f, bool)> = vec![];
        let _ = e.tick_ai(&targets, &enemy_targets, &[rogue], 0.05, now, open_ground());
        assert_eq!(
            e.target, None,
            "a hidden rogue two metres away goes unnoticed"
        );
        assert!(matches!(e.state, EnemyState::Idle));
        e.threat.insert(rogue, 5.0);
        let _ = e.tick_ai(&targets, &enemy_targets, &[rogue], 0.05, now, open_ground());
        assert_eq!(
            e.target,
            Some(rogue),
            "a hit from the shadows still provokes the mob"
        );
    }

    /// Shield Bash's stun freezes the state machine like mez, and taking
    /// damage does not end it (only mez breaks on damage).
    #[test]
    fn a_stunned_mob_neither_moves_nor_swings_and_a_hit_does_not_wake_it() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, middle(), template(), now);
        let player: EntityId = 1;
        let targets = vec![(
            player,
            Vec3f {
                x: 1.0,
                y: LEVEL,
                z: 0.0,
            },
        )];
        let enemy_targets: Vec<(EntityId, Vec3f, bool)> = vec![];
        let _ = e.tick_ai(&targets, &enemy_targets, &[], 0.05, now, open_ground());
        assert_eq!(e.target, Some(player));
        e.apply_cc(ActiveCc::new_stun(3.0));
        e.clear_mez();
        assert!(e.is_stunned(), "damage clears mez, never a stun");
        assert!(
            e.status_pairs().iter().any(|(n, _)| n == "Stunned"),
            "the frame says so"
        );
        let mut swung = false;
        for _ in 0..55 {
            let ev = e.tick_ai(&targets, &enemy_targets, &[], 0.05, now, open_ground());
            swung |= ev.hit.is_some();
        }
        assert!(!swung, "2.75 s of ticks inside the 3 s stun: no swing");
        assert!(e.pos.distance_to(middle()) < 1e-3, "and it did not move");
        let mut swung_after = false;
        for _ in 0..30 {
            let ev = e.tick_ai(&targets, &enemy_targets, &[], 0.05, now, open_ground());
            swung_after |= ev.hit.is_some();
        }
        assert!(swung_after, "once the stun runs out the mob swings again");
        assert!(!e.is_stunned());
    }

    /// A small aggro radius used to mean a short leash: 8 m aggro, 16 m leash,
    /// nukable from 20 m with no response. The floor closes that for every mob
    /// that aggros at all and leaves a dummy with no aggro passive.
    #[test]
    fn leash_never_falls_short_of_spell_reach() {
        let now = Instant::now();
        let mut small = template();
        small.aggro = 8.0;
        small.leash = None;
        let e = Entity::from_spawn(0, Vec3f::ZERO, small, now);
        assert!((e.leash_range() - super::super::MIN_LEASH_RANGE).abs() < 1e-6);
        // Both are constants, so this one is checked at compile time.
        const {
            assert!(
                super::super::MIN_LEASH_RANGE > super::super::RANGED_ATTACK_RANGE,
                "the floor must sit past bow reach or the hole stays open"
            )
        };
        for spell in super::super::spells::all() {
            assert!(
                super::super::MIN_LEASH_RANGE > spell.reach(),
                "{} reaches {} m, past the leash floor: a mob could be hit from beyond its own leash",
                spell.name,
                spell.reach()
            );
        }
        let mut wide = template();
        wide.aggro = 20.0;
        wide.leash = None;
        let e = Entity::from_spawn(0, Vec3f::ZERO, wide, now);
        assert!(
            (e.leash_range() - 40.0).abs() < 1e-6,
            "a long leash is untouched"
        );
        let mut passive = template();
        passive.aggro = 0.0;
        passive.leash = None;
        let e = Entity::from_spawn(0, Vec3f::ZERO, passive, now);
        assert_eq!(
            e.leash_range(),
            0.0,
            "a mob that never aggros stays passive"
        );
    }

    /// The other half of the same fix: an attacker beyond leash range is NOT
    /// acquired from idle — tick_chase would drop them on its first tick, so
    /// acquiring would only flap Idle -> Chase -> Leash forever.
    #[test]
    fn idle_enemy_ignores_threat_beyond_leash() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        let attacker: EntityId = 1;
        let pos = Vec3f {
            x: e.leash_range() + 5.0,
            y: 0.0,
            z: 0.0,
        };
        e.threat.insert(attacker, 12.0);
        let targets = vec![(attacker, pos)];
        let enemy_targets: Vec<(EntityId, Vec3f, bool)> = vec![];
        let _ = e.tick_ai(&targets, &enemy_targets, &[], 0.05, now, open_ground());
        assert_eq!(e.target, None, "beyond leash: stand and wait, don't flap");
        assert!(matches!(e.state, EnemyState::Idle));
        assert!(e.threat.is_empty(), "and it does not stay on its list");
    }

    /// A mob put to sleep where it stood comes for whoever did it when it
    /// wakes, and forgets them if they have walked on out of its leash. (It
    /// never forgot them: nobody else's list is ever cleared but a fighter's,
    /// and it had no fight.)
    #[test]
    fn a_sleeper_wakes_to_whoever_is_still_there() {
        let ann: EntityId = 1;
        for (pace, wakes_to) in [(0.0f32, Some(ann)), (0.25, None)] {
            let start = Instant::now();
            let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), start);
            let mut at = Vec3f {
                x: e.mob.aggro + 5.0,
                y: 0.0,
                z: 0.0,
            };
            e.apply_cc(ActiveCc::new_mez(12.0));
            e.resent(ann, 0.0);
            let mut now = start;
            for _ in 0..245 {
                now += Duration::from_millis(50);
                at.x += pace;
                let _ = e.tick_ai(&[(ann, at)], &[], &[], 0.05, now, open_ground());
            }
            assert!(!e.is_mezzed());
            assert_eq!(e.target, wakes_to, "walking on at {pace} m a tick");
            assert_eq!(e.threat.contains_key(&ann), wakes_to.is_some());
        }
    }

    /// An idle mob is a whole one: hurt, with nobody it would go for (whoever
    /// did it is out of the world, or was wiped from its lists in the tick of
    /// the blow), it goes home and is healed as any mob is that gets there. A
    /// dummy that answers nobody keeps its wounds.
    #[test]
    fn an_idle_mob_is_not_left_wounded() {
        for (aggro, healed) in [(10.0f32, true), (0.0, false)] {
            let now = Instant::now();
            let mut mob = template();
            (mob.aggro, mob.leash) = (aggro, None);
            let mut e = Entity::from_spawn(0, Vec3f::ZERO, mob, now);
            e.hp = e.max_hp * 0.5;
            let mut home = false;
            for tick in 1..=3u64 {
                let at = now + Duration::from_millis(50 * tick);
                home |= e
                    .tick_ai(&[], &[], &[], 0.05, at, open_ground())
                    .healed_home;
            }
            assert!(matches!(e.state, EnemyState::Idle));
            assert_eq!(home, healed, "aggro {aggro}: told as a mob healed at home");
            assert_eq!(e.hp == e.max_hp, healed, "aggro {aggro}");
        }
    }

    /// A charm ending hands the mob back as it was: same camp slot, same
    /// home, current HP, a fresh enemy id, and a named mob scaled once, not
    /// twice. Turned on its charmer it chases with threat, not aggro.
    #[test]
    fn released_from_charm_returns_the_same_mob_scaled_once() {
        let now = Instant::now();
        let home = Vec3f {
            x: 10.0,
            y: 0.0,
            z: -4.0,
        };
        let original = Entity::from_spawn(7, home, named_template("rotfang"), now);
        let scaled_dmg = original.mob.dmg;
        let scaled_hp = original.max_hp;
        // The charm arm's conversion: the scaled template rides onto the pet.
        let mut pet = Entity::from_pet_summon(42, original.pos, original.mob.clone(), now);
        pet.spawn_point_idx = original.spawn_point_idx;
        pet.spawn_pos = original.spawn_pos;
        pet.max_hp = original.max_hp;
        pet.hp = original.hp * 0.5;
        pet.pos = Vec3f {
            x: 12.0,
            y: 0.0,
            z: -1.0,
        };
        pet.charm_expires_at = Some(now);

        let mut back = Entity::released_from_charm(&pet, now);
        assert_eq!(IdKind::of(back.id), IdKind::Enemy, "an enemy id again");
        assert_ne!(back.id, original.id, "ids are never reused");
        assert_eq!(back.spawn_point_idx, 7, "the camp slot it still occupies");
        let close = |a: Vec3f, b: Vec3f| (a.x - b.x).abs() < 1e-6 && (a.z - b.z).abs() < 1e-6;
        assert!(close(back.spawn_pos, home), "home for the leash");
        assert!(close(back.pos, pet.pos), "it stands where the pet stood");
        assert!((back.hp - pet.hp).abs() < 1e-6, "the HP it had as a pet");
        assert!((back.max_hp - scaled_hp).abs() < 1e-6);
        assert_eq!(
            back.mob.dmg, scaled_dmg,
            "named damage multiplied once, not again"
        );
        assert_eq!(back.mob.named_id.as_deref(), Some("rotfang"));
        assert!(!back.is_pet() && back.charm_expires_at.is_none());
        assert_eq!(back.target, None, "hostility is the caller's call");

        back.turn_on(42, now);
        assert_eq!(back.target, Some(42));
        assert!(matches!(back.state, EnemyState::Chase));
        assert!(back.threat.get(&42).copied().unwrap_or(0.0) > 0.0);
        assert!(back.aggro.is_empty(), "no damage dealt, no aggro ledger");

        // Nobody to hate: it walks home from where the pet stood (3.6 m off).
        let after = |ticks: u64| now + Duration::from_millis(50 * ticks);
        let mut orphan = Entity::released_from_charm(&pet, now);
        orphan.lost_its_charmer(now);
        let _ = orphan.tick_ai(&[], &[], &[], 0.05, after(1), open_ground());
        assert!(
            matches!(orphan.state, EnemyState::Leash),
            "away from home: walk back"
        );
        assert_eq!(orphan.target, None);
        // One already at home is there a tick later, and as well as any
        // mob is that gets home. (It stood there half dead.)
        pet.pos = home;
        let mut at_home = Entity::released_from_charm(&pet, now);
        at_home.lost_its_charmer(now);
        for tick in [1, 2] {
            let _ = at_home.tick_ai(&[], &[], &[], 0.05, after(tick), open_ground());
        }
        assert!(matches!(at_home.state, EnemyState::Idle), "home");
        assert!(close(at_home.pos, home));
        assert_eq!(at_home.hp, at_home.max_hp, "healed as it got there");
    }

    /// A charm undoes nothing of what others had done. One that ends with its
    /// charmer gone leaves the creature to whoever had hurt it, as hurt as
    /// they had left it, and it walks home only when none of them is there;
    /// one that comes for its charmer comes for nobody else first.
    #[test]
    fn a_creature_out_of_a_charm_goes_on_with_whoever_had_hurt_it() {
        let now = Instant::now();
        let here = |x: f32| Vec3f { x, y: 0.0, z: 0.0 };
        let (charmer, hurt_it, hurt_it_more): (EntityId, EntityId, EntityId) = (42, 1, 2);
        let mut pet = Entity::from_pet_summon(charmer, here(12.0), named_template("rotfang"), now);
        pet.spawn_pos = here(60.0);
        pet.hp = 5.0;
        pet.charm_expires_at = Some(now);
        // (More than it has, and has ever had: it was healed in between.)
        let a_lot = pet.max_hp * 3.0;
        pet.charm_hate = HashMap::from([(hurt_it, 30.0), (hurt_it_more, a_lot)]);
        // The most was done by somebody it had let go of (they were past its
        // leash), and by somebody's pet: their kill, and not whom it hates.
        let (got_away, the_pets_owner): (EntityId, EntityId) = (3, 4);
        pet.charm_ledger = HashMap::from([(got_away, a_lot), (the_pets_owner, a_lot)]);

        let next = now + Duration::from_millis(50);
        for (there, comes_for) in [
            (&[hurt_it, hurt_it_more][..], Some(hurt_it_more)),
            (&[charmer, hurt_it, got_away], Some(hurt_it)),
            (&[charmer, got_away, the_pets_owner], None),
        ] {
            let targets: Vec<_> = there.iter().map(|who| (*who, here(20.0))).collect();
            let mut mob = Entity::released_from_charm(&pet, now);
            mob.lost_its_charmer(now);
            let _ = mob.tick_ai(&targets, &[], &[], 0.05, next, open_ground());
            assert_eq!(mob.target, comes_for, "{there:?} there");
            assert_eq!(mob.is_evading(next), comes_for.is_none(), "{there:?} there");
            assert_eq!((mob.hp, &mob.aggro), (5.0, &pet.charm_ledger));
        }

        let targets = [charmer, hurt_it, hurt_it_more].map(|who| (who, here(20.0)));
        let mut mob = Entity::released_from_charm(&pet, now);
        mob.turn_on(charmer, now);
        let _ = mob.tick_ai(&targets, &[], &[], 0.05, next, open_ground());
        assert_eq!(mob.target, Some(charmer));
    }

    /// What players do to a charmed creature they do to somebody's pet, and it
    /// has that back when the charm ends: two friends had any creature down to
    /// its last hit point that way, and it struck nobody for it. What other
    /// creatures did to it since it keeps, and what a buff had added it loses.
    #[test]
    fn a_creature_out_of_a_charm_has_nothing_of_what_players_did_to_the_pet() {
        let now = Instant::now();
        let (charmer, friend): (EntityId, EntityId) = (42, 7);
        let mut mob = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        mob.max_hp = 100.0;
        mob.hp = 70.0;
        mob.hurt_by(Some(friend), 10.0);
        assert_eq!((mob.hp, mob.charm_wounds), (60.0, 0.0), "no pet yet");

        for (struck, bitten, healed, left) in [
            (0.0, 0.0, 0.0, 60.0),
            (59.0, 0.0, 0.0, 60.0),
            (0.0, 20.0, 0.0, 40.0),
            (30.0, 20.0, 0.0, 40.0),
            (30.0, 20.0, 25.0, 65.0),
            (50.0, 0.0, 140.0, 100.0),
        ] {
            let mut pet = Entity::from_pet_summon(charmer, Vec3f::ZERO, template(), now);
            (pet.max_hp, pet.hp) = (mob.max_hp, mob.hp);
            pet.charm_expires_at = Some(now);
            let valor = |for_hp| {
                ActiveBuff::new_stat_buff("Valor".into(), 2, 0, 0, 0, 0, for_hp, 0.0, 60.0, now)
            };
            pet.apply_buff(valor(50.0));
            assert_eq!(pet.max_hp, 150.0, "it has its buff");
            pet.hurt_by(Some(friend), struck);
            pet.hp = (pet.hp - bitten + healed).min(pet.max_hp);

            let back = Entity::released_from_charm(&pet, now);
            let told = format!("struck {struck}, bitten {bitten}, healed {healed}");
            assert_eq!((back.hp, back.max_hp), (left, 100.0), "{told}");
            assert!(back.aggro.is_empty(), "{told}: nobody has a claim for it");
        }
    }

    /// Whoever takes something off a creature has a claim to it for so much:
    /// not for more than it had left, nor for a blow that took nothing.
    #[test]
    fn a_blow_counts_for_what_it_takes_off() {
        let now = Instant::now();
        let mut mob = Entity::from_spawn(0, Vec3f::ZERO, named_template("rotfang"), now);
        mob.hp = 10.0;
        for (who, amount, came_off, left) in [
            (Some(1), 4.0, 4.0, 6.0),
            (Some(2), 0.0, 0.0, 6.0),
            (None, 1.0, 1.0, 5.0),
            (Some(1), 2.0, 2.0, 3.0),
            (Some(2), 500.0, 3.0, 0.0),
            (Some(3), 500.0, 0.0, 0.0),
        ] {
            assert_eq!(mob.hurt_by(who, amount), came_off, "{who:?}'s {amount}");
            assert_eq!(mob.hp, left, "{who:?}'s {amount}");
        }
        assert_eq!(mob.aggro, HashMap::from([(1, 6.0), (2, 3.0)]));
    }

    /// One attack slow at a time, strongest wins: a weaker slow never
    /// replaces a stronger one that still holds; a stronger one replaces a
    /// weaker; an equal one refreshes. Other kinds are untouched.
    #[test]
    fn a_weaker_attack_slow_never_replaces_a_stronger_one() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        assert_eq!(e.attack_slow_pct(), 0);
        e.apply_cc(ActiveCc::new_attack_slow(0.10, 60.0)); // Torpor
        assert_eq!(e.attack_slow_pct(), 10);
        e.apply_cc(ActiveCc::new_attack_slow(0.05, 30.0)); // Slow, weaker
        assert_eq!(e.attack_slow_pct(), 10, "the weaker slow is ignored");
        assert_eq!(e.active_cc.len(), 1, "and never stacks beside it");
        e.apply_cc(ActiveCc::new_attack_slow(0.10, 5.0)); // equal: refresh
        assert!(
            (e.active_cc[0].remaining - 5.0).abs() < 1e-6,
            "an equal slow refreshes"
        );
        e.apply_cc(ActiveCc::new_attack_slow(0.35, 10.0)); // stronger
        assert_eq!(e.attack_slow_pct(), 35, "a stronger slow takes over");
        e.apply_cc(ActiveCc::new_root(3.0));
        assert_eq!(e.active_cc.len(), 2, "a root sits beside the slow");
    }

    /// Spell batch step 5: a DoT deals whole ticks of dps x 3 every three
    /// seconds, a re-cast refreshes rather than stacks, the last partial
    /// tick is never dealt, a tick breaks mez, and the DoTs end the moment
    /// the mob walks home or their caster leaves.
    #[test]
    fn a_dot_ticks_every_three_seconds_refreshes_and_ends_with_the_leash() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        let dot = |dps: f32, dur: f32| ActiveDot {
            name: "Entangle".into(),
            caster: 1,
            dps,
            dmg_type: protocol::world::DamageType::Physical,
            remaining: dur,
            tick_acc: 0.0,
            ticks_left: 0,
        };
        e.apply_dot(dot(5.0, 7.0));
        assert!(e.tick_dots(1.0).is_empty(), "no tick in the first second");
        assert!(e.tick_dots(1.9).is_empty(), "nor at 2.9 s");
        let t = e.tick_dots(0.1);
        assert_eq!(t.len(), 1, "one tick at 3 s");
        assert_eq!(t[0].amount, 15, "dps x 3");
        assert_eq!(t[0].caster, 1);
        e.apply_dot(dot(5.0, 7.0));
        assert_eq!(e.active_dots.len(), 1, "a re-cast refreshes, never stacks");
        assert_eq!(
            e.tick_dots(3.0).len(),
            1,
            "the refreshed dot ticks three seconds in"
        );
        assert_eq!(e.tick_dots(3.0).len(), 1, "and again at six");
        assert!(
            e.tick_dots(1.0).is_empty(),
            "seven seconds: no partial tick"
        );
        assert!(e.active_dots.is_empty(), "and the dot is gone");
        e.apply_cc(ActiveCc::new_mez(10.0));
        e.apply_dot(dot(5.0, 30.0));
        assert!(!e.is_mezzed(), "a dot landing breaks mez like any damage");
        e.transition(EnemyState::Leash, now);
        assert!(
            e.active_dots.is_empty(),
            "a mob walking home sheds its dots"
        );
        e.apply_dot(dot(5.0, 30.0));
        assert!(
            e.active_dots.is_empty(),
            "and takes none on the way (the review's walk-home farm)"
        );
        e.transition(EnemyState::Idle, now);
        e.apply_dot(dot(5.0, 30.0));
        e.clear_dots_from(1);
        assert!(
            e.active_dots.is_empty(),
            "the caster leaving ends their dots"
        );
    }

    /// At the real tick rate (20 Hz, dt 0.05) an 18 s Entangle deals exactly
    /// six ticks, the last one included: the count, not float drift between
    /// the two accumulators, decides when the DoT is spent.
    #[test]
    fn a_dot_at_the_real_tick_rate_deals_every_whole_tick() {
        let now = Instant::now();
        let mut e = Entity::from_spawn(0, Vec3f::ZERO, template(), now);
        e.apply_dot(ActiveDot {
            name: "Entangle".into(),
            caster: 1,
            dps: 5.0,
            dmg_type: protocol::world::DamageType::Physical,
            remaining: 18.0,
            tick_acc: 0.0,
            ticks_left: 0,
        });
        let mut dealt = 0;
        for _ in 0..(20 * 18 + 40) {
            dealt += e.tick_dots(0.05).len();
        }
        assert_eq!(dealt, 6, "18 s at 5 dps is six whole ticks");
        assert!(
            e.active_dots.is_empty(),
            "and the dot is gone once they are dealt"
        );
    }

    // ── Mobs at a face (the first hills) ─────────────────────────────────

    /// Three 10 m cells along x, centred on the origin: flat at 0 from
    /// x = -15 to -5, a face rising 20 m to x = 5 (63 degrees), a flat top at
    /// 20 m to x = 15.
    fn foot_and_top() -> crate::world::terrain::Terrain {
        let row = [0.0, 0.0, 20.0, 20.0];
        let heights: Vec<f32> = (0..4).flat_map(|_| row).collect();
        crate::world::terrain::Terrain::from_heights(3, 10.0, [0.0; 3], 0.0, heights).unwrap()
    }

    const TOP: Vec3f = Vec3f {
        x: 10.0,
        y: 20.0,
        z: 0.0,
    };

    /// Ticks `e` at 20 Hz for `secs`, checking it never climbs onto the face.
    fn tick_for(
        e: &mut Entity,
        targets: &[(EntityId, Vec3f)],
        enemy_targets: &[(EntityId, Vec3f, bool)],
        secs: f32,
        t: &crate::world::terrain::Terrain,
        start: Instant,
    ) -> Instant {
        let dt = 0.05;
        let mut now = start;
        for _ in 0..(secs / dt) as usize {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(targets, enemy_targets, &[], dt, now, t);
            assert!(
                e.pos.x < -4.99 || e.pos.y > 19.99,
                "on the face at {:?} ({:?})",
                e.pos,
                e.state
            );
        }
        now
    }

    /// Ticks `e` until its first step is refused (it has reached the foot of
    /// the face), and returns that instant: the stuck clock starts there.
    fn until_stuck(
        e: &mut Entity,
        targets: &[(EntityId, Vec3f)],
        enemy_targets: &[(EntityId, Vec3f, bool)],
        t: &crate::world::terrain::Terrain,
        start: Instant,
    ) -> Instant {
        let mut now = start;
        for _ in 0..200 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(targets, enemy_targets, &[], 0.05, now, t);
            if e.stuck.is_some() {
                return now;
            }
        }
        panic!("never reached the face: {:?}", e.pos);
    }

    /// A flat plate, 80 m across, with `prisms` standing on it.
    fn ground_with(prisms: &[crate::world::obstacles::Prism]) -> crate::world::terrain::Terrain {
        crate::world::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(std::sync::Arc::new(
            crate::world::obstacles::Obstacles::from_prisms(prisms).unwrap(),
        ))
    }

    fn on_plate(x: f32, z: f32) -> Vec3f {
        Vec3f { x, y: 0.0, z }
    }

    /// A mob set chasing `player` from `from`.
    fn chaser(from: Vec3f, player: EntityId, start: Instant) -> Entity {
        let mut e = Entity::from_spawn(0, from, template(), start);
        e.threat.insert(player, 10.0);
        e.target = Some(player);
        e.transition(EnemyState::Chase, start);
        e
    }

    /// A house stands square between a mob and its target. The mob is held
    /// at the wall, walks along it to its end, comes round and attacks; at
    /// no tick is it inside the house. Before obstacles it walked through
    /// the house; with obstacles and no way round, it would push into the
    /// wall until it gave up.
    #[test]
    fn a_mob_walks_round_a_house_to_its_target() {
        use crate::world::obstacles::Prism;
        let t = ground_with(&[Prism::rect(-5.0, -5.0, 5.0, 5.0, 0.0, 4.0)]);
        let start = Instant::now();
        let player: EntityId = 1;
        let mut e = chaser(on_plate(-12.0, 0.0), player, start);
        let targets = vec![(player, on_plate(12.0, 0.0))];
        let mut now = start;
        let mut arrived = None;
        for tick in 0..400 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(
                t.obstacles().is_free(P2::of(e.pos), BODY_RADIUS),
                "inside the house at {:?}",
                e.pos
            );
            if matches!(e.state, EnemyState::Attack) {
                arrived = Some(tick);
                break;
            }
        }
        assert!(
            arrived.is_some(),
            "never came round: {:?} at {:?}",
            e.state,
            e.pos
        );
        assert_eq!(e.target, Some(player));
    }

    /// A long wall with the target standing a few metres behind its middle,
    /// the mob arriving at either end of the stretch facing the target. A
    /// greedy walker never rounds it: every step toward the target slides
    /// back to the point nearest the target. Walking on along the wall until
    /// the run at the target is clear does, from both sides.
    #[test]
    fn a_mob_rounds_a_long_wall_to_a_target_close_behind_it() {
        use crate::world::obstacles::Prism;
        let t = ground_with(&[Prism::rect(0.0, -8.0, 0.4, 8.0, 0.0, 4.0)]);
        let player: EntityId = 1;
        let targets = vec![(player, on_plate(4.0, 0.0))];
        for from_z in [-3.0f32, 3.0, 0.0] {
            let start = Instant::now();
            let mut e = chaser(on_plate(-6.0, from_z), player, start);
            let mut now = start;
            let mut arrived = false;
            // The shorter way round is about 22 m at 2.5 m/s.
            for _ in 0..(14.0 / 0.05) as usize {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                assert!(
                    t.obstacles().is_free(P2::of(e.pos), BODY_RADIUS),
                    "inside the wall at {:?}",
                    e.pos
                );
                assert!(
                    matches!(e.state, EnemyState::Chase | EnemyState::Attack),
                    "from z = {from_z} it gave up at {:?}",
                    e.pos
                );
                if matches!(e.state, EnemyState::Attack) {
                    arrived = true;
                    break;
                }
            }
            assert!(
                arrived,
                "from z = {from_z} it never came round: {:?} at {:?}",
                e.state, e.pos
            );
            // It took the nearer end of the wall.
            if from_z != 0.0 {
                assert!(
                    e.pos.z * from_z >= -1.0,
                    "from z = {from_z} it went the long way round, to {:?}",
                    e.pos
                );
            }
        }
    }

    /// A house 12 m by 10 m, its walls 0.3 m thick, with one door, 1.1 m wide,
    /// in the middle of its west wall (x = 0).
    fn house_with_a_door() -> crate::world::terrain::Terrain {
        use crate::world::obstacles::Prism;
        ground_with(&[
            Prism::rect(0.0, -5.0, 0.3, -0.55, 0.0, 3.0),
            Prism::rect(0.0, 0.55, 0.3, 5.0, 0.0, 3.0),
            Prism::rect(0.0, -5.3, 12.0, -5.0, 0.0, 3.0),
            Prism::rect(0.0, 5.0, 12.0, 5.3, 0.0, 3.0),
            Prism::rect(11.7, -5.0, 12.0, 5.0, 0.0, 3.0),
            Prism::door(0.0, -0.55, 0.3, 0.55, 0.0, 2.3),
        ])
    }

    /// A creature of `faction` chases a player standing in the house, the
    /// door step's part played here (a door asked for is opened the same
    /// tick): how it ended, and how often it asked.
    fn chase_into_the_house(
        t: &crate::world::terrain::Terrain,
        faction: &str,
        from: Vec3f,
        player_at: Vec3f,
        secs: f32,
    ) -> (Entity, usize) {
        let player: EntityId = 1;
        let targets = vec![(player, player_at)];
        let start = Instant::now();
        let mut e = chaser(from, player, start);
        e.mob.faction = Some(faction.into());
        let mut now = start;
        let mut asked = 0;
        for _ in 0..(secs / 0.05) as usize {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, t);
            assert!(
                t.obstacles()
                    .is_free_at(P2::of(e.pos), BODY_RADIUS, Span::on_foot(e.pos.y)),
                "inside a wall at {:?}",
                e.pos
            );
            if let Some(door) = e.held_at_door.take() {
                asked += 1;
                assert!(t.obstacles().set_open(door, true), "it was open already");
            }
            if matches!(e.state, EnemyState::Attack | EnemyState::Leash) {
                break;
            }
        }
        (e, asked)
    }

    /// The door a step is refused by is the one before the feet, and not
    /// another as near behind them or beside.
    #[test]
    fn the_door_asked_for_is_the_one_before_its_feet() {
        use crate::world::obstacles::Prism;
        // Two doors 1.4 m apart, and a body between them.
        let t = ground_with(&[
            Prism::door(-0.9, -0.6, -0.7, 0.6, 0.0, 2.3),
            Prism::door(0.7, -0.6, 0.9, 0.6, 0.0, 2.3),
        ]);
        let at = |x: f32, z: f32| Vec3f { x, y: 0.0, z };
        for (from, to, door) in [
            (at(0.29, 0.0), at(0.49, 0.0), Some(1)),
            (at(-0.29, 0.0), at(-0.49, 0.0), Some(0)),
            (at(0.29, 0.0), at(0.09, 0.0), None),
            (at(-0.29, 0.0), at(-0.09, 0.0), None),
            (at(0.0, 0.0), at(0.0, 0.2), None),
            (at(0.29, 0.0), at(0.29, 0.0), None),
        ] {
            assert_eq!(feet_door(&t, from, to), door, "{from:?} to {to:?}");
        }
        t.obstacles().set_open(1, true);
        assert_eq!(feet_door(&t, at(0.29, 0.0), at(0.49, 0.0)), None);
    }

    /// The user's rule of 2026-12-22: humanoids and the undead open a shut door
    /// in their way, animals do not. The one runs in and fights; the other is
    /// held at the door as at any wall, takes no damage after its first second
    /// there, and gives up.
    #[test]
    fn a_bandit_opens_the_door_and_a_wolf_is_held_at_it() {
        let inside = on_plate(6.0, 0.0);
        for faction in ["bandits", "restless_dead", "gnoll_raiders"] {
            let t = house_with_a_door();
            let (e, asked) = chase_into_the_house(&t, faction, on_plate(-8.0, 0.0), inside, 9.0);
            assert_eq!(
                (e.state, asked),
                (EnemyState::Attack, 1),
                "{faction}: {:?}",
                e.pos
            );
            assert!(e.pos.x > 0.7, "{faction} came in: {:?}", e.pos);
        }
        let t = house_with_a_door();
        let (e, asked) = chase_into_the_house(&t, "wildlife", on_plate(-8.0, 0.0), inside, 14.0);
        assert_eq!((e.state, asked), (EnemyState::Leash, 0));
        assert!(
            e.pos.x < 0.0,
            "a wolf came through a shut door: {:?}",
            e.pos
        );
        assert!(!t.obstacles().is_open(0));
        // The same wolf, the door left open: in it comes.
        t.obstacles().set_open(0, true);
        let (e, _) = chase_into_the_house(&t, "wildlife", on_plate(-8.0, 0.0), inside, 9.0);
        assert_eq!(e.state, EnemyState::Attack, "{:?}", e.pos);
    }

    /// Somebody in the house who has the door open for a moment now and then
    /// has no more than those moments of the wolf outside: what it saw through
    /// the open door is not so once the door is shut. (It went by it for two
    /// seconds, in which every blow landed, and a door opened until it stopped
    /// evading, and shut again, kept it open to everybody for good; the
    /// way-round soak, 2026-12-29.)
    #[test]
    fn a_door_opened_for_a_moment_is_worth_that_moment() {
        let player: EntityId = 1;
        let t = house_with_a_door();
        let start = Instant::now();
        let mut e = chaser(on_plate(-0.8, 0.0), player, start);
        e.mob.faction = Some("wildlife".into());
        let targets = vec![(player, on_plate(9.0, 0.0))];
        let (mut now, mut open, mut opened, mut held) = (start, 0, 0, false);
        for tick in 0..400 {
            now += Duration::from_millis(50);
            // Held at the door, and rooted before it, facing it.
            if tick == 5 {
                (e.pos, e.detour) = (on_plate(-0.6, 0.0), None);
                e.apply_cc(ActiveCc {
                    kind: CcKind::Root,
                    remaining: 60.0,
                });
            }
            // Open while it evades, and shut the moment it does not.
            let opens = tick > 40 && e.is_evading(now);
            opened += usize::from(t.obstacles().set_open(0, opens) && opens);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            if e.state != EnemyState::Chase {
                break;
            }
            // (From when the door first held it.)
            held |= e.stuck.is_some();
            open += usize::from(held && !opens && !e.is_evading(now));
        }
        assert!(opened > 3, "the door was opened {opened} times");
        assert!(
            open <= GRACE_TICKS,
            "open for {open} ticks with the door shut, in {opened} openings"
        );
    }

    /// And what it saw of its walk at one pace is not what it does at another:
    /// snared, or let go of, it looks again.
    #[test]
    fn what_it_saw_of_its_walk_is_so_at_that_pace_alone() {
        let player: EntityId = 1;
        let t = house_with_a_door();
        let mut e = chaser(on_plate(-3.0, 0.0), player, Instant::now());
        let at = on_plate(9.0, 0.0);
        let asked = |e: &mut Entity| {
            let _ = e.way_shut(&t, at);
            e.look.map(|look| look.ticks)
        };
        assert_eq!(asked(&mut e), Some(1));
        assert_eq!(asked(&mut e), Some(2), "of somebody who stays it is good");
        e.apply_cc(ActiveCc {
            kind: CcKind::Snare { factor_pct: 50 },
            remaining: 5.0,
        });
        assert_eq!(asked(&mut e), Some(1), "snared, it looks again");
        assert_eq!(asked(&mut e), Some(2));
        e.active_cc.clear();
        assert_eq!(asked(&mut e), Some(1), "and when it is let go of");
    }

    /// A wide door met at a slant: its leaf turns the step aside and stops nothing,
    /// and the creature opens it all the same, for its way leads through. (The
    /// shipyard's shed: it slid by, came back along the wall and slid by again until
    /// it gave up.)
    #[test]
    fn a_creature_opens_a_wide_door_it_meets_at_a_slant() {
        use crate::world::obstacles::Prism;
        let wall = |x0: f32, z0: f32, x1: f32, z1: f32| Prism::rect(x0, z0, x1, z1, 0.0, 4.0);
        let house = || {
            vec![
                wall(-1.0, 6.0, 3.6, 6.2),
                wall(6.4, 6.0, 12.0, 6.2),
                wall(-1.2, -2.0, -1.0, 6.2),
                wall(12.0, -2.0, 12.2, 6.2),
                wall(-1.2, -2.2, 12.2, -2.0),
                Prism::door(3.6, 6.0, 6.4, 6.2, 0.0, 3.0),
            ]
        };
        for (from_x, player_x) in [(-4.0, 9.4), (-1.0, 9.4), (2.0, 9.4), (5.0, 9.4), (8.0, 0.6)] {
            let t = ground_with(&house());
            let (e, asked) = chase_into_the_house(
                &t,
                "bandits",
                on_plate(from_x, 14.0),
                on_plate(player_x, 3.0),
                12.0,
            );
            assert_eq!(
                (e.state, asked),
                (EnemyState::Attack, 1),
                "from x = {from_x}: {:?}",
                e.pos
            );
        }
        // Behind the same door a closet a metre deep: it leads nowhere, and is slid by.
        let mut closet = house();
        closet.push(wall(3.4, 4.8, 6.6, 5.0));
        closet.push(wall(3.4, 5.0, 3.6, 6.0));
        closet.push(wall(6.4, 5.0, 6.6, 6.0));
        let t = ground_with(&closet);
        let (e, asked) =
            chase_into_the_house(&t, "bandits", on_plate(-4.0, 14.0), on_plate(9.4, 3.0), 7.0);
        assert_eq!((e.state, asked), (EnemyState::Chase, 0), "{:?}", e.pos);
        assert!(e.pos.x > 6.4, "it went by the door: {:?}", e.pos);
    }

    /// Met well to the side of the door, the wall is walked along to it: to a
    /// creature that opens doors a shut one is where the wall ends, and it does
    /// not walk on past it.
    #[test]
    fn a_creature_that_opens_doors_finds_the_one_along_the_wall() {
        for (from_z, player_z) in [(-3.5f32, 1.2f32), (3.5, -1.2), (-4.0, 0.0)] {
            let t = house_with_a_door();
            let (e, asked) = chase_into_the_house(
                &t,
                "bandits",
                on_plate(-7.0, from_z),
                on_plate(6.0, player_z),
                12.0,
            );
            assert_eq!(
                (e.state, asked),
                (EnemyState::Attack, 1),
                "from z = {from_z}: {:?}",
                e.pos
            );
        }
    }

    /// One that opens doors is not kept from anybody by a shut one, on the walk it
    /// takes in its head either (`Entity::own_walk`), nor in what it calls a run
    /// free: bumped by a crate on its way and held since, it comes on in the
    /// open, where it can be struck, is let go after its second of running,
    /// opens the door and fights. A wolf's walk ends at the house, and from the
    /// crate on it is held: it takes no blow after its second, and gives up.
    #[test]
    fn a_shut_door_keeps_out_the_walk_in_a_wolfs_head_and_not_in_a_bandits() {
        use crate::world::obstacles::Prism;
        // The house of `house_with_a_door`, its door 1.6 m wide (a straight run
        // from beside the crate goes through it), and a crate square in the
        // way, 24 m before it.
        let house = || {
            ground_with(&[
                Prism::rect(0.0, -5.0, 0.3, -0.8, 0.0, 3.0),
                Prism::rect(0.0, 0.8, 0.3, 5.0, 0.0, 3.0),
                Prism::rect(0.0, -5.3, 12.0, -5.0, 0.0, 3.0),
                Prism::rect(0.0, 5.0, 12.0, 5.3, 0.0, 3.0),
                Prism::rect(11.7, -5.0, 12.0, 5.0, 0.0, 3.0),
                Prism::door(0.0, -0.8, 0.3, 0.8, 0.0, 2.3),
                Prism::rect(-25.0, -0.6, -24.0, 0.6, 0.0, 2.0),
            ])
        };
        for (faction, comes_in) in [("bandits", true), ("wildlife", false)] {
            let t = house();
            let player: EntityId = 1;
            let targets = vec![(player, on_plate(6.0, 0.0))];
            let start = Instant::now();
            let mut e = chaser(on_plate(-30.0, 0.0), player, start);
            e.mob.faction = Some(faction.into());
            // (The run is 36 m, a metre past the shortest leash.)
            e.mob.leash = Some(80.0);
            let mut now = start;
            // Ticks on the open ground between the crate and the house: open
            // to a blow there, or not; and on the last of it, still held.
            let (mut open, mut evading, mut held_on, mut bumped) = (0, 0, 0, false);
            for _ in 0..(45.0 / 0.05) as usize {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                bumped |= e.stuck.is_some();
                if let Some(door) = e.held_at_door.take() {
                    t.obstacles().set_open(door, true);
                }
                if (-21.0..-4.0).contains(&e.pos.x) && e.state == EnemyState::Chase {
                    if e.is_evading(now) {
                        evading += 1;
                    } else {
                        open += 1;
                    }
                    if e.pos.x > -15.0 && e.held_lately() {
                        held_on += 1;
                    }
                }
                if matches!(e.state, EnemyState::Attack | EnemyState::Leash) {
                    break;
                }
            }
            assert!(bumped, "{faction}: the crate never held it");
            if comes_in {
                assert_eq!(e.state, EnemyState::Attack, "{faction}: {:?}", e.pos);
                assert!(e.pos.x > 0.7, "{faction} came in: {:?}", e.pos);
                assert!(
                    open > 100 && evading == 0,
                    "{faction}: {evading} ticks out of reach of a blow on open ground, {open} in it"
                );
                assert_eq!(
                    held_on, 0,
                    "{faction}: still held after a second and more of running free at a door it opens"
                );
            } else {
                assert_eq!(e.state, EnemyState::Leash, "{faction}: {:?}", e.pos);
                assert!(e.pos.x < 0.0, "{faction} came in: {:?}", e.pos);
                assert!(
                    evading > 60 && open == 0,
                    "{faction}: {open} ticks open to a blow on its way to a house it cannot enter, \
                     {evading} not"
                );
            }
        }
    }

    /// A door is opened where the way leads through it. A house that only
    /// stands between a creature and whoever it is after is walked round, by
    /// one that opens doors as by a wolf: its door stays shut. (It opened the
    /// door, went in, was held at the far wall and gave up in there.)
    #[test]
    fn a_creature_that_opens_doors_goes_round_a_house_in_its_way() {
        for faction in ["bandits", "restless_dead", "wildlife"] {
            for (from, behind) in [
                (on_plate(-8.0, 0.0), on_plate(16.0, 0.0)),
                (on_plate(-8.0, 0.0), on_plate(16.0, 3.0)),
                (on_plate(-8.0, 2.0), on_plate(16.0, -2.0)),
                (on_plate(-8.0, -4.0), on_plate(14.0, 4.0)),
            ] {
                let t = house_with_a_door();
                let (e, asked) = chase_into_the_house(&t, faction, from, behind, 20.0);
                assert_eq!(
                    (e.state, asked),
                    (EnemyState::Attack, 0),
                    "{faction} from {from:?} after somebody at {behind:?}: {:?}",
                    e.pos
                );
                assert!(!t.obstacles().is_open(0));
            }
        }
    }

    /// Two houses in a line, each with its door toward the creature, and
    /// whoever it is after in the far one: it goes round the near house, whose
    /// door leads nowhere, and opens the far one's.
    #[test]
    fn a_creature_passes_by_the_door_of_the_wrong_house_and_opens_the_right_one() {
        use crate::world::obstacles::Prism;
        let wall = |x0: f32, z0: f32, x1: f32, z1: f32| Prism::rect(x0, z0, x1, z1, 0.0, 3.0);
        // A house `deep` metres from its west wall at `x`, 8 m wide, with a
        // door in the middle of that wall.
        let house = |x: f32, deep: f32| {
            vec![
                wall(x, -4.0, x + 0.3, -0.55),
                wall(x, 0.55, x + 0.3, 4.0),
                wall(x, -4.3, x + deep, -4.0),
                wall(x, 4.0, x + deep, 4.3),
                wall(x + deep - 0.3, -4.0, x + deep, 4.0),
                Prism::door(x, -0.55, x + 0.3, 0.55, 0.0, 2.3),
            ]
        };
        for (from_z, in_z) in [(0.0f32, 0.0f32), (1.5, -1.0), (-3.0, 2.0)] {
            let t = ground_with(&[house(0.0, 8.0), house(14.0, 10.0)].concat());
            let (e, asked) = chase_into_the_house(
                &t,
                "bandits",
                on_plate(-8.0, from_z),
                on_plate(19.0, in_z),
                30.0,
            );
            assert_eq!(
                (e.state, asked),
                (EnemyState::Attack, 1),
                "from z = {from_z}: {:?}",
                e.pos
            );
            assert!(e.pos.x > 14.3, "it is in the far house: {:?}", e.pos);
            assert!(!t.obstacles().is_open(0), "the near house's door");
            assert!(t.obstacles().is_open(1), "the far house's door");
        }
    }

    /// A row of three houses, a door to each along the street, and whoever it
    /// is after behind the row: it weighs each door it comes to once, opens
    /// none, and goes round the end of the row. (With one door in mind at a
    /// time it went to and fro between two of them until it gave up.)
    #[test]
    fn a_creature_goes_round_a_row_of_houses_whose_doors_lead_nowhere() {
        use crate::world::obstacles::Prism;
        let wall = |x0: f32, z0: f32, x1: f32, z1: f32| Prism::rect(x0, z0, x1, z1, 0.0, 3.0);
        let row = || {
            // Three houses 4 m wide and 5 m deep, their west walls on x = 0.
            let mut prisms = vec![
                wall(0.0, -6.3, 5.0, -6.0),
                wall(0.0, 6.0, 5.0, 6.3),
                wall(4.7, -6.0, 5.0, 6.0),
                wall(0.3, -2.15, 4.7, -1.85),
                wall(0.3, 1.85, 4.7, 2.15),
                wall(0.0, -6.0, 0.3, -4.55),
                wall(0.0, -3.45, 0.3, -0.55),
                wall(0.0, 0.55, 0.3, 3.45),
                wall(0.0, 4.55, 0.3, 6.0),
            ];
            prisms.extend(
                [-4.0f32, 0.0, 4.0].map(|z| Prism::door(0.0, z - 0.55, 0.3, z + 0.55, 0.0, 2.3)),
            );
            ground_with(&prisms)
        };
        for (from_z, behind_z) in [(0.0f32, 0.0f32), (0.0, 3.0), (4.0, -4.0), (-2.0, 1.0)] {
            let t = row();
            let (e, asked) = chase_into_the_house(
                &t,
                "bandits",
                on_plate(-8.0, from_z),
                on_plate(9.0, behind_z),
                30.0,
            );
            assert_eq!(
                (e.state, asked),
                (EnemyState::Attack, 0),
                "from z = {from_z} after somebody at z = {behind_z}: {:?}",
                e.pos
            );
            assert!(t.obstacles().open_doors().is_empty());
        }
    }

    /// Whoever it is after stands in a room with no way in, behind a house
    /// with a door: no walk gets it there, through the door or round, so the
    /// door stays shut, and it gives up outside as a wolf does.
    #[test]
    fn a_door_that_leads_to_nobody_is_left_shut() {
        use crate::world::obstacles::Prism;
        let wall = |x0: f32, z0: f32, x1: f32, z1: f32| Prism::rect(x0, z0, x1, z1, 0.0, 3.0);
        for faction in ["bandits", "wildlife"] {
            let t = ground_with(&[
                wall(0.0, -5.0, 0.3, -0.55),
                wall(0.0, 0.55, 0.3, 5.0),
                wall(0.0, -5.3, 12.0, -5.0),
                wall(0.0, 5.0, 12.0, 5.3),
                wall(11.7, -5.0, 12.0, 5.0),
                Prism::door(0.0, -0.55, 0.3, 0.55, 0.0, 2.3),
                // A cell of its own in the back of the house, walled all round.
                wall(7.0, -2.0, 7.3, 2.0),
                wall(7.0, -2.3, 11.7, -2.0),
                wall(7.0, 2.0, 11.7, 2.3),
            ]);
            let (e, asked) =
                chase_into_the_house(&t, faction, on_plate(-8.0, 0.0), on_plate(9.5, 0.0), 30.0);
            assert_eq!(
                (e.state, asked),
                (EnemyState::Leash, 0),
                "{faction}: {:?}",
                e.pos
            );
            assert!(!t.obstacles().is_open(0));
        }
    }

    /// Somebody stands in a one-room house with one door, anywhere in it, and
    /// a creature that opens doors comes for them from anywhere round it.
    /// From the door's side it gets to them every time: it makes for the
    /// doorway, lines up before the door and goes through, wherever they
    /// stand to it. From the far sides it gets to most; the rest are further
    /// round the house than its clock lets it walk to the door
    /// (`MOB_STUCK_SECS`).
    ///
    /// And one that does not get there is worth its second and no more, as a
    /// wolf at the wall is (rule C5): on its way to a doorway it is held, and
    /// evades. One that does get there is held on that way all the same:
    /// whoever it is after may be gone before it is round to the door.
    ///
    /// (It found the door only where its run at them led straight through it:
    /// 264 of these 600 chases got there, and 106 of the 175 from the door's
    /// side. Then, making for doorways, 536 did, and 26 of the rest were open
    /// to every blow for up to six seconds on their way round the house
    /// before they gave up: the steps to the place before a door went as
    /// aimed, and nothing held them. 544 get there now. 2026-12-23.)
    #[test]
    fn a_creature_that_opens_doors_gets_to_somebody_in_a_house() {
        /// The ticks a mob that never gets there may be struck in, once
        /// something has held it: its second, and the half second after the
        /// last step that was held.
        const WORTH: u32 = ((crate::world::EVADE_GRACE_SECS
            + crate::world::EVADE_REFUSAL_RECENT_SECS)
            / 0.05) as u32;
        let mut from_the_door_side = Vec::new();
        let mut from_round_it = Vec::new();
        for z in [-7.0f32, -4.0, -1.5, 0.0, 1.5, 4.0, 7.0] {
            from_the_door_side.push(on_plate(-8.0, z));
            from_round_it.push(on_plate(20.0, z));
        }
        for x in [-4.0f32, 2.0, 6.0, 10.0, 16.0] {
            from_round_it.push(on_plate(x, -13.0));
            from_round_it.push(on_plate(x, 13.0));
        }
        let mut inside = Vec::new();
        for x in [1.2f32, 3.0, 6.0, 9.0, 10.8] {
            for z in [-4.0f32, -2.0, 0.0, 2.0, 4.0] {
                inside.push(on_plate(x, z));
            }
        }
        let gets_there = |from: Vec3f, at: Vec3f| {
            let t = house_with_a_door();
            let player: EntityId = 1;
            let targets = vec![(player, at)];
            let start = Instant::now();
            let mut e = chaser(from, player, start);
            e.mob.faction = Some("bandits".into());
            e.mob.leash = Some(80.0);
            let mut now = start;
            // Whether anything has held it yet, the ticks since in which a
            // blow would have landed, and those of them on its way to a
            // doorway.
            let (mut held, mut open, mut open_by_door) = (false, 0u32, 0u32);
            for _ in 0..(60.0 / 0.05) as usize {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                assert!(
                    t.obstacles()
                        .is_free_at(P2::of(e.pos), BODY_RADIUS, Span::on_foot(e.pos.y)),
                    "inside a wall at {:?}",
                    e.pos
                );
                if let Some(door) = e.held_at_door.take() {
                    t.obstacles().set_open(door, true);
                }
                if matches!(e.state, EnemyState::Attack | EnemyState::Leash) {
                    break;
                }
                held |= e.stuck.is_some();
                let struck = held && !e.is_evading(now);
                open += u32::from(struck);
                open_by_door += u32::from(struck && e.through.is_some());
            }
            let there = e.state == EnemyState::Attack;
            assert!(
                there || open <= WORTH,
                "from {from:?} it never got to somebody at {at:?}, and could be struck \
                 for {open} ticks on the way"
            );
            // (Whether or not it gets there: whoever it is after may walk off
            // before it is round to the door, and it has come for nothing.)
            assert!(
                open_by_door <= WORTH,
                "from {from:?}, after somebody at {at:?}, it could be struck for \
                 {open_by_door} ticks on its way to a doorway"
            );
            there
        };
        for &from in &from_the_door_side {
            for &at in &inside {
                assert!(
                    gets_there(from, at),
                    "from {from:?} it never got to somebody at {at:?}"
                );
            }
        }
        let got = from_round_it
            .iter()
            .flat_map(|&from| inside.iter().map(move |&at| (from, at)))
            .filter(|&(from, at)| gets_there(from, at))
            .count();
        let of = from_round_it.len() * inside.len();
        println!(
            "it got to all {} from the door's side and to {got} of {of} from round the house",
            from_the_door_side.len() * inside.len()
        );
        assert!(
            got * 100 >= of * 85,
            "from round the house it got to {got} of {of}"
        );
    }

    /// A creature that opens doors, indoors, after somebody outside who
    /// stands round the side of the house: no walk of its own gets it out of
    /// a shut room, and the door is not on its way to them. It makes for the
    /// doorway from its own side, opens the door, and comes round the house.
    /// A wolf shut in the same room gives up in it.
    #[test]
    fn a_creature_shut_in_a_house_comes_out_by_its_door() {
        use crate::world::obstacles::Prism;
        let wall = |x0: f32, z0: f32, x1: f32, z1: f32| Prism::rect(x0, z0, x1, z1, 0.0, 3.0);
        // Six metres by six, the door in the middle of the west wall.
        let house_prisms = || {
            vec![
                wall(0.0, -3.0, 0.3, -0.55),
                wall(0.0, 0.55, 0.3, 3.0),
                wall(0.0, -3.3, 6.0, -3.0),
                wall(0.0, 3.0, 6.0, 3.3),
                wall(5.7, -3.0, 6.0, 3.0),
                Prism::door(0.0, -0.55, 0.3, 0.55, 0.0, 2.3),
            ]
        };
        let house = || ground_with(&house_prisms());
        for outside in [on_plate(3.0, 6.0), on_plate(4.0, -6.5), on_plate(8.5, 1.0)] {
            let t = house();
            let (e, asked) = chase_into_the_house(&t, "bandits", on_plate(3.0, 0.0), outside, 30.0);
            assert_eq!(
                (e.state, asked),
                (EnemyState::Attack, 1),
                "after somebody at {outside:?}: {:?}",
                e.pos
            );
            // The same with a crate between it and the door: it has no clear
            // run to the doorway, which is then weighed as one gone through
            // toward whoever it is after first, and from its own side second.
            let mut prisms = house_prisms();
            prisms.push(Prism::rect(1.75, 1.0, 2.35, 1.6, 0.0, 1.5));
            let t = ground_with(&prisms);
            let (e, asked) = chase_into_the_house(&t, "bandits", on_plate(3.0, 0.0), outside, 30.0);
            assert_eq!(
                (e.state, asked),
                (EnemyState::Attack, 1),
                "round a crate, after somebody at {outside:?}: {:?}",
                e.pos
            );
            let t = house();
            let (e, asked) =
                chase_into_the_house(&t, "wildlife", on_plate(3.0, 0.0), outside, 30.0);
            assert_eq!(
                (e.state, asked),
                (EnemyState::Leash, 0),
                "a wolf: {:?}",
                e.pos
            );
            assert!(
                e.pos.x > 0.3 && e.pos.x < 5.7 && e.pos.z.abs() < 3.0,
                "a wolf got out of a shut room: {:?}",
                e.pos
            );
        }
    }

    /// A creature that opens doors with next to no room to turn: in a closet
    /// hardly wider than itself, the door in the wall beside it, somebody out
    /// past the wall before it. The one step it has takes it into the corner
    /// by the door, the way on along that wall is the door, and a door that
    /// turns a step along a wall is asked for (`Feet::step_to`); it comes out
    /// and round the closet. A wolf in there gives up in it.
    #[test]
    fn a_creature_in_a_closet_comes_out_by_the_door_beside_it() {
        use crate::world::obstacles::Prism;
        let wall = |x0: f32, z0: f32, x1: f32, z1: f32| Prism::rect(x0, z0, x1, z1, 0.0, 3.0);
        // 0.9 m by 0.9 m inside, the door the whole of its north side.
        let closet = || {
            ground_with(&[
                wall(-0.3, -0.75, 0.0, 0.75),
                wall(0.9, -0.75, 1.2, 0.75),
                wall(0.0, -0.75, 0.9, -0.45),
                Prism::door(0.0, 0.45, 0.9, 0.75, 0.0, 2.3),
            ])
        };
        let (inside, outside) = (on_plate(0.45, 0.0), on_plate(5.0, 0.0));
        let t = closet();
        let (e, asked) = chase_into_the_house(&t, "bandits", inside, outside, 30.0);
        assert_eq!(
            (e.state, asked),
            (EnemyState::Attack, 1),
            "stood at {:?}",
            e.pos
        );
        let t = closet();
        let (e, asked) = chase_into_the_house(&t, "wildlife", inside, outside, 30.0);
        assert_eq!(
            (e.state, asked),
            (EnemyState::Leash, 0),
            "a wolf: {:?}",
            e.pos
        );
        assert!(
            e.pos.x > 0.0 && e.pos.x < 0.9 && e.pos.z.abs() < 0.45,
            "a wolf got out of a shut closet: {:?}",
            e.pos
        );
    }

    /// A wall can end where a mob cannot go: in deep water, or against a
    /// cliff. It turns back there and goes round the other end, as it does
    /// from a corner. (Refused by the ground and not by the wall, it stood at
    /// that end until it gave up on somebody ten paces off by the other; the
    /// review of 2026-12-23, as old as the walk along a wall.)
    #[test]
    fn a_wall_that_ends_in_water_or_at_a_cliff_is_walked_the_other_way() {
        use crate::world::obstacles::{Obstacles, Prism};
        // Level ground that past z = -3 falls gently into a lake, or rises
        // sheer.
        let past = |by: f32| {
            let heights = (-30..=30i32)
                .flat_map(|iz| {
                    (0..=60).map(move |_| (by * (iz + 3).min(0) as f32).clamp(-9.0, 9.0))
                })
                .collect();
            crate::world::terrain::Terrain::from_heights(60, 1.0, [0.0; 3], -20.0, heights).unwrap()
        };
        let lake = past(1.0).with_waters(std::sync::Arc::new(
            crate::world::water::Waters::new(vec![crate::world::water::Water {
                name: "the lake".into(),
                center: [0.0, 0.0],
                level: -0.5,
                radius: 60.0,
            }])
            .unwrap(),
        ));
        for (what, t, ends) in [("a lake", lake, -4.5f32), ("a cliff", past(-8.0), -2.7)] {
            let t = t.with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(&[Prism::rect(0.0, ends, 0.4, 8.0, -9.0, 3.0)]).unwrap(),
            ));
            let ann: EntityId = 1;
            let targets = vec![(ann, on_plate(6.0, 0.0))];
            let start = Instant::now();
            let mut e = chaser(on_plate(-6.0, 0.0), ann, start);
            e.mob.speed = 3.2;
            let (mut now, mut nearest) = (start, f32::MAX);
            while e.state == EnemyState::Chase && now < start + Duration::from_secs(30) {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                nearest = nearest.min(e.pos.z);
            }
            assert!(
                nearest < -2.0,
                "{what}: it never tried that end ({nearest})"
            );
            assert_eq!(e.state, EnemyState::Attack, "{what}: stood at {:?}", e.pos);
        }
    }

    /// Or where it is too low for it, or where it could only step down into a
    /// gap too narrow for it: it turns back from those as well.
    #[test]
    fn a_wall_that_ends_under_a_beam_or_at_a_gap_is_walked_the_other_way() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let floor = |x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32| {
            let mut p = Prism::rect(x0, z0, x1, z1, base, top);
            p.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            p
        };
        let wall = Prism::rect(0.0, -4.5, 0.4, 8.0, -9.0, 5.0);
        // The ground rises past z = -1, under a deck that does not.
        let rising = (-30..=30i32)
            .flat_map(|iz| (0..=60).map(move |_| 0.3 * (-1 - iz).max(0) as f32))
            .collect();
        let beam = crate::world::terrain::Terrain::from_heights(60, 1.0, [0.0; 3], -20.0, rising)
            .unwrap()
            .with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(&[wall.clone(), floor(-8.0, -9.0, 0.0, -1.5, 2.4, 2.7)])
                    .unwrap(),
            ));
        // A raised walk along the wall, and a kerb nearly as high just past
        // the end of it.
        let gap = ground_with(&[
            wall,
            floor(-3.0, -3.0, 0.0, 8.6, 0.0, 1.0),
            floor(-8.0, -3.9, 0.0, -3.6, 0.0, 0.95),
        ]);
        for (what, t, from, turned) in [
            ("a beam", beam, on_plate(-6.0, 0.0), -1.8),
            (
                "a gap",
                gap,
                Vec3f {
                    y: 1.0,
                    ..on_plate(-2.0, 0.0)
                },
                -2.7,
            ),
        ] {
            let ann: EntityId = 1;
            let targets = vec![(ann, on_plate(6.0, 0.0))];
            let start = Instant::now();
            let mut e = chaser(from, ann, start);
            e.mob.speed = 3.2;
            let (mut now, mut nearest) = (start, f32::MAX);
            while e.state == EnemyState::Chase && now < start + Duration::from_secs(30) {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                nearest = nearest.min(e.pos.z);
            }
            assert!(
                nearest < turned && nearest > -4.0,
                "{what}: it went that way to {nearest}"
            );
            assert_eq!(e.state, EnemyState::Attack, "{what}: stood at {:?}", e.pos);
        }
    }

    /// The way it was going round something is the way to one person: turned
    /// on another, it looks for his. (It went on along the wall away from him
    /// until its time was up.)
    #[test]
    fn a_way_round_is_forgotten_with_whoever_it_led_to() {
        use crate::world::obstacles::Prism;
        // She stands square behind it, nearer its one end; he by the other.
        let t = ground_with(&[Prism::rect(0.0, -16.0, 0.4, 20.0, 0.0, 3.0)]);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let targets = vec![(ann, on_plate(4.0, -2.0)), (bob, on_plate(4.0, 19.5))];
        let start = Instant::now();
        let mut e = chaser(on_plate(-1.0, 0.0), ann, start);
        e.mob.speed = 1.8;
        e.threat.insert(bob, 5.0);
        let mut now = start;
        for _ in 0..20 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
        }
        assert!(
            e.detour.is_some_and(|(_, along)| along < -0.5),
            "it set off toward her end: {:?}",
            e.detour
        );
        e.threat.insert(bob, 1_000.0);
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(30) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert_eq!(e.target, Some(bob), "it gave up on him at {:?}", e.pos);
        }
        assert_eq!(e.state, EnemyState::Attack, "it stood at {:?}", e.pos);
    }

    /// A held mob that has since had a second of steps all taken as aimed is
    /// no longer held, whether or not it has gained on its target: it bumped
    /// a tree in a chase and ran on. One step that is not as aimed starts the
    /// second again.
    #[test]
    fn a_clean_second_ends_the_stuck_clock() {
        let t0 = Instant::now();
        let at = |s: f32| t0 + Duration::from_secs_f32(s);
        let goal = Some(7);
        let mut e = idle_entity();
        assert!(
            !e.stuck_too_long(Stride::Held, goal, 10.0, t0),
            "held: the clock starts"
        );
        assert!(e.stuck.is_some());
        // Half a second clean, one held step, most of a second clean: still held.
        for i in 1..=10 {
            let _ = e.stuck_too_long(Stride::Clear, goal, 10.5, at(i as f32 * 0.05));
        }
        let _ = e.stuck_too_long(Stride::Held, goal, 10.5, at(0.55));
        for i in 12..=30 {
            let _ = e.stuck_too_long(Stride::Clear, goal, 11.0, at(i as f32 * 0.05));
        }
        assert!(e.stuck.is_some(), "0.95 s clean is not yet a second");
        // The second completes, the target further off than ever: free.
        for i in 31..=33 {
            let _ = e.stuck_too_long(Stride::Clear, goal, 12.0, at(i as f32 * 0.05));
        }
        assert!(e.stuck.is_none(), "a clean second ends it");

        // Glances are not clear steps: a mob circling a crate that holds its
        // target glances off its sides (well over a second at a time) and
        // turns at its corners, and the clock keeps running to MOB_STUCK_SECS
        // however long it does.
        let mut e = idle_entity();
        let _ = e.stuck_too_long(Stride::Held, goal, 3.0, t0);
        let mut gave_up = false;
        for i in 1..=170 {
            let stride = if i % 25 == 0 {
                Stride::Held
            } else {
                Stride::Glance
            };
            gave_up |= e.stuck_too_long(stride, goal, 3.0, at(i as f32 * 0.05));
        }
        assert!(gave_up, "a mob glancing round its target's top gives up");
    }

    /// A trunk on the way costs a mob a step aside and nothing else: it
    /// slides round, arrives, and is never evading on the way (a fight in a
    /// wood must not turn mobs immune at every tree).
    #[test]
    fn a_mob_slides_round_a_trunk_and_never_evades() {
        use crate::world::obstacles::Prism;
        let t = ground_with(&[Prism::round(0.0, 0.2, 0.3, 6, 0.0, 8.0)]);
        let start = Instant::now();
        let player: EntityId = 1;
        let mut e = chaser(on_plate(-8.0, 0.0), player, start);
        let targets = vec![(player, on_plate(8.0, 0.0))];
        let mut now = start;
        let mut arrived = false;
        for _ in 0..200 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(
                t.obstacles().is_free(P2::of(e.pos), BODY_RADIUS),
                "inside the trunk at {:?}",
                e.pos
            );
            assert!(!e.is_evading(now), "evading at a tree, at {:?}", e.pos);
            if matches!(e.state, EnemyState::Attack) {
                arrived = true;
                break;
            }
        }
        assert!(arrived, "never arrived: {:?} at {:?}", e.state, e.pos);
    }

    /// A wall lying at a shallow angle across a chase turns the mob aside,
    /// and the mob slides along it nearly as fast as it ran: that is not
    /// being held. Its stuck clock never starts on the slide, so a mob
    /// brushing past trees and walls after a fleeing player neither turns
    /// immune nor gives the chase up eight seconds later.
    #[test]
    fn a_mob_glancing_along_a_wall_is_not_held() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_WALK};
        // 8.5 m of wall, 0.4 m thick, at twenty degrees to the chase.
        let wall = Prism {
            flags: FLAG_WALK | FLAG_SIGHT,
            base: 0.0,
            top: 3.0,
            sight_scale: 1.0,
            corners: vec![
                P2::new(-4.0, -0.5),
                P2::new(4.0, 2.4),
                P2::new(3.864, 2.776),
                P2::new(-4.136, -0.124),
            ],
        };
        let t = crate::world::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(
            std::sync::Arc::new(Obstacles::from_prisms(&[wall]).unwrap()),
        );
        let start = Instant::now();
        let player: EntityId = 1;
        let mut e = chaser(on_plate(-8.0, 0.6), player, start);
        let targets = vec![(player, on_plate(9.0, 2.2))];
        let mut now = start;
        let mut slid = false;
        let mut arrived = false;
        for _ in 0..300 {
            now += Duration::from_millis(50);
            let before = e.pos;
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            // Along the wall's face, short of its far end.
            if e.pos.x > -3.0 && e.pos.x < 3.0 {
                slid |= (e.pos.z - before.z) > 0.01;
                assert!(e.stuck.is_none(), "held on a slide at {:?}", e.pos);
                assert!(!e.is_evading(now));
            }
            if matches!(e.state, EnemyState::Attack) {
                arrived = true;
                break;
            }
        }
        assert!(slid, "the wall turned it aside");
        assert!(
            arrived,
            "and it came round the end: {:?} at {:?}",
            e.state, e.pos
        );
    }

    /// A mob in a dead end (three walls, its target beyond the closed one)
    /// has no way round: it is evading once the grace has passed, so nobody
    /// kills it through the wall, and gives up after `MOB_STUCK_SECS`.
    #[test]
    fn a_mob_in_a_dead_end_evades_and_gives_up() {
        use crate::world::obstacles::Prism;
        let t = ground_with(&[
            Prism::rect(4.0, -6.0, 5.0, 6.0, 0.0, 4.0),
            Prism::rect(-10.0, -6.0, 5.0, -5.0, 0.0, 4.0),
            Prism::rect(-10.0, 5.0, 5.0, 6.0, 0.0, 4.0),
        ]);
        let start = Instant::now();
        let player: EntityId = 1;
        let mut e = chaser(on_plate(-8.0, 0.0), player, start);
        let targets = vec![(player, on_plate(12.0, 0.0))];
        let mut now = start;
        // To the closed end: the clock starts at the first step not taken as aimed.
        while e.stuck.is_none() {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(
                now.duration_since(start).as_secs_f32() < 10.0,
                "never reached the wall"
            );
        }
        let held_at = now;
        let mut evaded = false;
        while now.duration_since(held_at).as_secs_f32() < crate::world::MOB_STUCK_SECS - 0.5 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(e.pos.x < 4.0, "through the wall at {:?}", e.pos);
            if now.duration_since(held_at).as_secs_f32() > crate::world::EVADE_GRACE_SECS + 0.2 {
                assert!(e.is_evading(now), "not evading while held, at {:?}", e.pos);
                evaded = true;
            }
        }
        assert!(evaded);
        assert!(matches!(e.state, EnemyState::Chase), "still trying");
        for _ in 0..20 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
        }
        assert!(
            matches!(e.state, EnemyState::Leash | EnemyState::Idle),
            "gave up: {:?}",
            e.state
        );
        assert_eq!(e.target, None);
    }

    #[test]
    fn a_mob_at_a_face_stops_and_gives_up() {
        let t = foot_and_top();
        let start = Instant::now();
        let player: EntityId = 1;
        let foot = Vec3f {
            x: -8.0,
            y: 0.0,
            z: 0.0,
        };
        let mut e = Entity::from_spawn(0, foot, template(), start);
        e.threat.insert(player, 10.0);
        e.target = Some(player);
        e.transition(EnemyState::Chase, start);
        let targets = vec![(player, TOP)];
        // Walk to the foot; the clock starts at the first refused step.
        let at_foot = until_stuck(&mut e, &targets, &[], &t, start);
        let now = tick_for(
            &mut e,
            &targets,
            &[],
            crate::world::MOB_STUCK_SECS - 0.5,
            &t,
            at_foot,
        );
        assert!(
            matches!(e.state, EnemyState::Chase),
            "still trying: {:?}",
            e.state
        );
        assert!(
            e.pos.x > -5.5,
            "it reached the foot of the face: {:?}",
            e.pos
        );
        tick_for(&mut e, &targets, &[], 1.0, &t, now);
        assert!(
            matches!(e.state, EnemyState::Leash | EnemyState::Idle),
            "gave up: {:?}",
            e.state
        );
        assert_eq!(e.target, None);
        assert!(e.threat.is_empty() && e.aggro.is_empty());

        // The control: the same chase on flat ground reaches the target.
        let flat = crate::world::terrain::Terrain::flat(3, 10.0, 0.0);
        let mut c = Entity::from_spawn(0, foot, template(), start);
        c.threat.insert(player, 10.0);
        c.target = Some(player);
        c.transition(EnemyState::Chase, start);
        let level = vec![(player, Vec3f { y: 0.0, ..TOP })];
        let mut now = start;
        for _ in 0..200 {
            now += Duration::from_millis(50);
            let _ = c.tick_ai(&level, &[], &[], 0.05, now, &flat);
        }
        assert!(matches!(c.state, EnemyState::Attack), "{:?}", c.state);
    }

    /// WoW's evade (`is_evading`, the user's call of 2026-11-05): a mob held
    /// below a face takes damage through the grace, then evades through the
    /// hold and the whole walk home, and fights again at home. One that is no
    /// longer being refused is not held; a pet never evades.
    #[test]
    fn a_mob_held_below_a_face_evades_until_it_is_home() {
        let t = foot_and_top();
        let start = Instant::now();
        let player: EntityId = 1;
        let foot = Vec3f {
            x: -8.0,
            y: 0.0,
            z: 0.0,
        };
        let mut e = Entity::from_spawn(0, foot, template(), start);
        e.threat.insert(player, 10.0);
        e.target = Some(player);
        e.transition(EnemyState::Chase, start);
        assert!(!e.is_evading(start), "a mob getting somewhere fights");
        let targets = vec![(player, TOP)];
        let at_foot = until_stuck(&mut e, &targets, &[], &t, start);
        let grace = Duration::from_secs_f32(crate::world::EVADE_GRACE_SECS);
        let mut now = at_foot;
        let mut leashed = false;
        for _ in 0..1000 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            match e.state {
                EnemyState::Chase if now.duration_since(at_foot) < grace => {
                    assert!(!e.is_evading(now), "inside the grace it takes damage");
                }
                EnemyState::Chase => {
                    assert!(e.is_evading(now), "held past the grace it evades");
                    // A mob the slope rule stopped refusing (it brushed the
                    // face, then moved freely) is not held.
                    let free = now
                        + Duration::from_secs_f32(crate::world::EVADE_REFUSAL_RECENT_SECS + 0.1);
                    assert!(!e.is_evading(free), "not refused lately: not held");
                }
                EnemyState::Leash => {
                    leashed = true;
                    assert!(e.is_evading(now), "it evades on the walk home");
                }
                _ => break,
            }
        }
        assert!(leashed, "it gave up and walked home");
        assert!(matches!(e.state, EnemyState::Idle), "{:?}", e.state);
        assert!(!e.is_evading(now), "home, it fights again");

        let mut pet = Entity::from_spawn(0, foot, template(), start);
        pet.owner = Some(9);
        pet.state = EnemyState::Leash;
        assert!(!pet.is_evading(now), "a pet never evades");
    }

    /// EQ's hate list (`next_hater_or_home`): when the tank dies, the mob
    /// turns on the healer who also has hate; when the healer dies too it
    /// walks home. A target that runs past the leash is forgotten the same
    /// way, its damage kept as kill credit.
    #[test]
    fn a_mob_whose_target_dies_turns_on_the_next_hater() {
        let t = crate::world::terrain::Terrain::flat(3, 10.0, 0.0);
        let start = Instant::now();
        let at = |x: f32| Vec3f { x, y: 0.0, z: 0.0 };
        let (tank, healer): (EntityId, EntityId) = (1, 2);
        let mut e = Entity::from_spawn(0, at(0.0), template(), start);
        e.threat.insert(tank, 50.0);
        e.threat.insert(healer, 10.0);
        e.aggro.insert(tank, 50.0);
        e.target = Some(tank);
        e.transition(EnemyState::Attack, start);
        let mut now = start + Duration::from_millis(50);

        // The tank dies: the death sweep (`wipe_hate`) drops its hate and
        // the mob's target, and a dead player leaves the AI's target list.
        e.threat.remove(&tank);
        e.aggro.remove(&tank);
        e.target = None;
        let healer_only = vec![(healer, at(6.0))];
        let _ = e.tick_ai(&healer_only, &[], &[], 0.05, now, &t);
        assert_eq!(e.target, Some(healer), "it turns on the healer");
        assert!(matches!(e.state, EnemyState::Chase), "{:?}", e.state);

        // The healer dies too: nobody left, it walks home.
        e.threat.remove(&healer);
        e.target = None;
        now += Duration::from_millis(50);
        let _ = e.tick_ai(&[], &[], &[], 0.05, now, &t);
        assert_eq!(e.target, None);
        assert!(matches!(e.state, EnemyState::Leash), "{:?}", e.state);

        // A target past the leash: forgotten (no hate, its damage kept) and
        // the mob turns on the attacker still in reach.
        let mut f = Entity::from_spawn(0, at(0.0), template(), start);
        f.threat.insert(tank, 50.0);
        f.threat.insert(healer, 10.0);
        f.aggro.insert(tank, 50.0);
        f.target = Some(tank);
        f.transition(EnemyState::Chase, start);
        let far = f.leash_range() + 5.0;
        let both = vec![(tank, at(far)), (healer, at(6.0))];
        let _ = f.tick_ai(&both, &[], &[], 0.05, now, &t);
        assert_eq!(f.target, Some(healer), "past the leash, the next hater");
        assert!(!f.threat.contains_key(&tank), "the runner's hate is gone");
        assert_eq!(f.aggro.get(&tank), Some(&50.0), "its kill credit stays");
    }

    #[test]
    fn a_pet_that_cannot_reach_its_owner_warps_to_them() {
        let t = foot_and_top();
        let start = Instant::now();
        let owner: EntityId = 1;
        let foot = Vec3f {
            x: -8.0,
            y: 0.0,
            z: 0.0,
        };
        let mut pet = Entity::from_pet_summon(owner, foot, template(), start);
        let targets = vec![(owner, TOP)];
        let at_foot = until_stuck(&mut pet, &targets, &[], &t, start);
        let now = tick_for(
            &mut pet,
            &targets,
            &[],
            crate::world::MOB_STUCK_SECS - 0.5,
            &t,
            at_foot,
        );
        assert!(pet.pos.x < -4.99, "held at the foot: {:?}", pet.pos);
        let _ = tick_for(&mut pet, &targets, &[], 1.0, &t, now);
        assert!(
            pet.pos.distance_to(TOP) < 1.0,
            "beside its owner on top: {:?}",
            pet.pos
        );
    }

    /// With its owner a storey up, a pet in the room under them is within the follow
    /// distance over the ground and not with them: it warps to them like one below a
    /// ledge. Under a GM in flight, or beside a table its owner stands on, it is.
    #[test]
    fn a_pet_a_storey_from_its_owner_has_not_arrived() {
        use crate::world::obstacles::{Prism, FLAG_STAND};
        let stand = |mut p: Prism| {
            p.flags |= FLAG_STAND;
            p
        };
        let t = ground_with(&[
            stand(Prism::rect(-6.0, -6.0, 6.0, 6.0, 2.8, 3.1)),
            stand(Prism::rect(20.0, -1.0, 22.0, 1.0, 0.0, 0.9)),
        ]);
        let start = Instant::now();
        let at = |x: f32, y: f32| Vec3f { x, y, z: 0.0 };
        // Where a pet ends whose owner stands at a spot, or paces two metres to
        // either side of it.
        let followed = |owner_at: Vec3f, paces: bool, pet_at: Vec3f| {
            let mut pet = Entity::from_pet_summon(1, pet_at, template(), start);
            let ticks = ((crate::world::MOB_STUCK_SECS * 2.0) / 0.05) as u32;
            for n in 1..=ticks {
                let swing = if paces {
                    2.0 * (n as f32 * 0.1).sin()
                } else {
                    0.0
                };
                let owner = at(owner_at.x + swing, owner_at.y);
                let now = start + Duration::from_millis(50) * n;
                let _ = pet.tick_ai(&[(1, owner)], &[], &[], 0.05, now, &t);
            }
            pet.pos
        };
        // Upstairs, downstairs, and off the floor upstairs (in the air of a jump).
        for (owner_at, floor, pet_at) in [
            (at(1.0, 3.1), 3.1, at(0.0, 0.0)),
            (at(1.0, 0.0), 0.0, at(0.0, 3.1)),
            (at(1.0, 4.2), 3.1, at(0.0, 0.0)),
        ] {
            for paces in [false, true] {
                let pet = followed(owner_at, paces, pet_at);
                assert!(
                    (pet.y - floor).abs() < 0.01 && pet.xz_distance_to(owner_at) < 5.0,
                    "{owner_at:?}, pacing {paces}: {pet:?}"
                );
            }
        }
        for owner_at in [at(30.0, 12.0), at(21.0, 0.9)] {
            let beside = at(owner_at.x - 2.5, 0.0);
            let pet = followed(owner_at, false, beside);
            assert_eq!(pet.into_tuple(), beside.into_tuple(), "{owner_at:?}");
        }
    }

    #[test]
    fn a_pet_drops_a_target_it_cannot_reach() {
        let t = foot_and_top();
        let start = Instant::now();
        let owner: EntityId = 1;
        let enemy: EntityId = ENEMY_ID_BASE + 5;
        let foot = Vec3f {
            x: -8.0,
            y: 0.0,
            z: 0.0,
        };
        let mut pet = Entity::from_pet_summon(owner, foot, template(), start);
        pet.target = Some(enemy);
        // The owner stands beside the pet, so the follow branch holds still.
        let targets = vec![(owner, Vec3f { x: -9.0, ..foot })];
        let enemies = vec![(enemy, TOP, true)];
        let at_foot = until_stuck(&mut pet, &targets, &enemies, &t, start);
        let now = tick_for(
            &mut pet,
            &targets,
            &enemies,
            crate::world::MOB_STUCK_SECS - 0.5,
            &t,
            at_foot,
        );
        assert_eq!(pet.target, Some(enemy), "still trying");
        let _ = tick_for(&mut pet, &targets, &enemies, 1.0, &t, now);
        assert_eq!(pet.target, None, "dropped the target it cannot reach");
    }

    /// The review's find: any accepted step used to stop the clock, so a mob
    /// sliding along a face's foot after a player walking the lip above, never
    /// closing, never gave up. Steps that get no closer keep it running; coming
    /// STUCK_PROGRESS_M closer, or a new goal, stops it.
    #[test]
    fn the_stuck_clock_runs_through_steps_that_get_no_closer() {
        let t0 = Instant::now();
        let at = |s: f32| t0 + Duration::from_secs_f32(s);
        let goal = Some(7);
        let mut e = idle_entity();
        assert!(
            !e.stuck_too_long(Stride::Clear, goal, 10.0, t0),
            "a step taken starts nothing"
        );
        assert!(e.stuck.is_none());
        assert!(
            !e.stuck_too_long(Stride::Held, goal, 10.0, t0),
            "a refused step starts the clock"
        );
        // Steps taken, none closer, past the window: it has been held.
        for i in 1..170 {
            let held = e.stuck_too_long(
                if i % 3 != 0 {
                    Stride::Clear
                } else {
                    Stride::Held
                },
                goal,
                10.2,
                at(i as f32 * 0.05),
            );
            assert_eq!(
                held,
                i as f32 * 0.05 >= crate::world::MOB_STUCK_SECS,
                "tick {i}"
            );
        }
        // A metre closer than it began: no longer stuck.
        assert!(!e.stuck_too_long(Stride::Clear, goal, 8.9, at(8.5)));
        assert!(e.stuck.is_none());
        // A new goal starts afresh (the review: a target switch inherited the
        // old target's time).
        assert!(!e.stuck_too_long(Stride::Held, goal, 10.0, at(9.0)));
        assert!(
            !e.stuck_too_long(Stride::Held, Some(8), 4.0, at(17.5)),
            "a new goal is not held yet"
        );
        assert_eq!(e.stuck.map(|c| c.goal), Some(Some(8)));
    }

    /// The review's find: giving up wiped the whole hate list, so a Warrior
    /// meleeing the mob at the foot while a caster on the lip held the top
    /// threat got free swings at a mob walking home. It forgets only the
    /// target it cannot reach and turns on the attacker it can.
    #[test]
    fn a_mob_that_gives_up_turns_on_an_attacker_it_can_reach() {
        let t = foot_and_top();
        let start = Instant::now();
        let caster: EntityId = 1;
        let warrior: EntityId = 2;
        let foot = Vec3f {
            x: -8.0,
            y: 0.0,
            z: 0.0,
        };
        let mut e = Entity::from_spawn(0, foot, template(), start);
        e.threat.insert(caster, 20.0);
        e.threat.insert(warrior, 10.0);
        e.target = Some(caster);
        e.transition(EnemyState::Chase, start);
        let beside = Vec3f {
            x: -12.0,
            y: 0.0,
            z: 6.0,
        };
        let targets = vec![(caster, TOP), (warrior, beside)];
        let at_foot = until_stuck(&mut e, &targets, &[], &t, start);
        tick_for(
            &mut e,
            &targets,
            &[],
            crate::world::MOB_STUCK_SECS + 0.2,
            &t,
            at_foot,
        );
        assert_eq!(
            e.target,
            Some(warrior),
            "turned on the attacker it can reach"
        );
        assert!(!e.threat.contains_key(&caster), "forgot the one it cannot");
        assert!(e.threat.contains_key(&warrior));
        assert!(
            matches!(e.state, EnemyState::Chase | EnemyState::Attack),
            "still fighting: {:?}",
            e.state
        );
    }

    // ── Wandering (roam.rs) ──────────────────────────────────────────────

    use crate::world::roam::Region;
    use crate::world::terrain::Terrain;
    use rand::SeedableRng;

    const TICK: f32 = 0.05;

    /// An 800 m flat plate and its roam map.
    fn roam_plate() -> (Terrain, RoamMap) {
        let t = Terrain::flat(40, 20.0, 0.0);
        let map = RoamMap::build(&t, (0.0, 0.0));
        (t, map)
    }

    /// A circle 300 m south of the town.
    fn south() -> Region {
        Region {
            center: [0.0, 300.0],
            radius: 90.0,
            min_from_town: 0.0,
            z_min: None,
            z_max: None,
        }
    }

    fn wanderer(pos: Vec3f, region: Region, now: Instant) -> Entity {
        let mut e = Entity::from_spawn(60, pos, template(), now);
        e.roam = Some(Roam {
            region,
            night_only: false,
            pack: false,
            pause_until: None,
            goal: None,
            solo_until: None,
        });
        e
    }

    fn xz(x: f32, z: f32) -> Vec3f {
        Vec3f { x, y: 0.0, z }
    }

    /// A wanderer's walk: it picks a leg, ambles along it at `ROAM_SPEED_MULT`
    /// of its speed facing the way it goes, arrives, stands at least
    /// `ROAM_PAUSE_MIN`, and sets off again within `ROAM_PAUSE_MAX`. All the
    /// while it is Idle (never the evading walk home), on the roam map, in
    /// its region and outside the town.
    #[test]
    fn a_wanderer_walks_a_leg_at_an_amble_then_stands_a_while() {
        let (ground, map) = roam_plate();
        let mut rng = rand::rngs::StdRng::seed_from_u64(11);
        let mut now = Instant::now();
        let mut e = wanderer(xz(0.0, 300.0), south(), now);
        let amble = e.mob.speed * roam::ROAM_SPEED_MULT * TICK;
        let mut walked_ticks = 0;
        let mut arrived_at: Option<Instant> = None;
        // The first leg: at most ROAM_LEG_MAX at the amble.
        for _ in 0..(roam::ROAM_LEG_MAX / amble) as usize + 10 {
            let before = e.pos;
            e.tick_roam(&map, None, TICK, now, &ground, &mut rng);
            now += Duration::from_millis(50);
            let step = e.pos.xz_distance_to(before);
            assert!(
                step <= amble + 1e-4,
                "a step of {step} at an amble of {amble}"
            );
            assert_eq!(e.state, EnemyState::Idle);
            assert!(!e.is_evading(now), "a wanderer on its legs can be hit");
            assert!(map.roamable(e.pos.x, e.pos.z) && south().contains(e.pos.x, e.pos.z));
            if step > 0.0 {
                walked_ticks += 1;
                let facing = (e.pos.x - before.x).atan2(e.pos.z - before.z);
                assert!((e.yaw - facing).abs() < 1e-3, "it faces the way it walks");
            }
            let walk = e.roam.expect("a wanderer");
            if walk.goal.is_none() && walk.pause_until.is_some() {
                arrived_at = Some(now);
                break;
            }
        }
        let arrived_at = arrived_at.expect("the leg ends");
        let leg = walked_ticks as f32 * amble;
        assert!(
            (roam::ROAM_LEG_MIN - 1.5..=roam::ROAM_LEG_MAX + 0.5).contains(&leg),
            "a leg of {leg} m"
        );
        // It stands for the pause.
        let stood_at = e.pos;
        let mut moved_after = None;
        for tick in 0..(roam::ROAM_PAUSE_MAX / TICK) as usize + 5 {
            e.tick_roam(&map, None, TICK, now, &ground, &mut rng);
            now += Duration::from_millis(50);
            if e.pos.xz_distance_to(stood_at) > 0.0 {
                moved_after = Some(tick as f32 * TICK);
                break;
            }
        }
        let stood = moved_after.expect("it sets off again");
        assert!(
            stood >= roam::ROAM_PAUSE_MIN - 0.1 && now >= arrived_at,
            "it stood only {stood} s"
        );
    }

    /// A plateau 40 m up with a cliff down its south side, away from the
    /// town: ground at z < 0 is the top, at z > 10 the bottom, between them a
    /// face (76 degrees). The grid is centred on x = 1000.
    fn cliff() -> Terrain {
        let gs = 8;
        let mut heights = vec![0.0; (gs + 1) * (gs + 1)];
        for iz in 0..=4 {
            for ix in 0..=gs {
                heights[iz * (gs + 1) + ix] = 40.0;
            }
        }
        Terrain::from_heights(gs, 10.0, [1000.0, 0.0, 0.0], 0.0, heights).expect("grid")
    }

    fn everywhere() -> Region {
        Region {
            center: [1000.0, 0.0],
            radius: 100.0,
            min_from_town: 0.0,
            z_min: None,
            z_max: None,
        }
    }

    /// A wanderer never walks onto a face, in EITHER direction. The slope
    /// rule alone refuses only a step that rises onto one, and a mob never
    /// falls, so it would walk down a cliff pinned to it and into ground it
    /// cannot leave. A leg across the cliff's lip ends at the lip, at once
    /// (no stuck clock runs), and one from the foot ends at the foot.
    #[test]
    fn a_roam_step_onto_a_face_is_refused_going_down_as_well_as_up() {
        let ground = cliff();
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        let now = Instant::now();

        // From the top, toward the bottom.
        let top = RoamMap::build(&ground, (1000.0, -30.0));
        assert!(top.roamable(1000.0, -1.0) && !top.roamable(1000.0, 5.0));
        let mut e = wanderer(ground.ground_vec(xz(1000.0, -3.0)), everywhere(), now);
        e.roam = e.roam.map(|w| Roam {
            goal: Some((1000.0, 30.0)),
            ..w
        });
        let mut t = now;
        for _ in 0..200 {
            e.tick_roam(&top, None, TICK, t, &ground, &mut rng);
            t += Duration::from_millis(50);
            assert!(e.pos.z <= 1e-3, "it walked off the lip to z = {}", e.pos.z);
            assert!((e.pos.y - 40.0).abs() < 1e-3, "it is still on the top");
        }
        let walk = e.roam.expect("a wanderer");
        assert!(e.pos.z > -0.2, "it walked to the lip");
        assert!(e.stuck.is_none(), "no stuck clock runs for a leg");
        assert!(
            walk.goal != Some((1000.0, 30.0)),
            "the leg across the cliff was dropped"
        );
        // The slope rule alone would have let it down.
        assert!(ground.slope_ok(e.pos, xz(1000.0, 0.5)));

        // From the bottom, toward the top.
        let bottom = RoamMap::build(&ground, (1000.0, 30.0));
        let mut e = wanderer(ground.ground_vec(xz(1000.0, 13.0)), everywhere(), now);
        e.roam = e.roam.map(|w| Roam {
            goal: Some((1000.0, -30.0)),
            ..w
        });
        let mut t = now;
        for _ in 0..200 {
            e.tick_roam(&bottom, None, TICK, t, &ground, &mut rng);
            t += Duration::from_millis(50);
            assert!(e.pos.z >= 10.0 - 1e-3 && e.pos.y.abs() < 1e-3);
        }
    }

    /// Root holds a wanderer where it stands and snare slows its amble; a
    /// mezzed or stunned one, a charmed one (a pet) and one in a fight do not
    /// walk at all.
    #[test]
    fn root_holds_a_wanderer_snare_slows_it_and_only_an_idle_mob_walks() {
        let (ground, map) = roam_plate();
        let mut rng = rand::rngs::StdRng::seed_from_u64(2);
        let now = Instant::now();
        let start = xz(0.0, 300.0);
        let step_of = |prepare: &dyn Fn(&mut Entity), rng: &mut rand::rngs::StdRng| {
            let mut e = wanderer(start, south(), now);
            prepare(&mut e);
            e.tick_roam(&map, None, TICK, now, &ground, rng);
            e.pos.xz_distance_to(start)
        };
        let amble = template().speed * roam::ROAM_SPEED_MULT * TICK;
        assert!((step_of(&|_| {}, &mut rng) - amble).abs() < 1e-4);
        assert_eq!(
            step_of(&|e| e.apply_cc(ActiveCc::new_root(10.0)), &mut rng),
            0.0
        );
        let snared = step_of(&|e| e.apply_cc(ActiveCc::new_snare(0.5, 10.0)), &mut rng);
        assert!((snared - amble * 0.5).abs() < 1e-4, "half speed: {snared}");
        assert_eq!(
            step_of(&|e| e.apply_cc(ActiveCc::new_mez(10.0)), &mut rng),
            0.0
        );
        assert_eq!(
            step_of(&|e| e.apply_cc(ActiveCc::new_stun(10.0)), &mut rng),
            0.0
        );
        assert_eq!(step_of(&|e| e.owner = Some(7), &mut rng), 0.0, "a pet");
        assert_eq!(
            step_of(&|e| e.transition(EnemyState::Chase, now), &mut rng),
            0.0
        );
        assert_eq!(
            step_of(&|e| e.transition(EnemyState::Leash, now), &mut rng),
            0.0
        );
        // A camp mob (no roam record) never walks.
        let mut camp = Entity::from_spawn(0, start, template(), now);
        camp.tick_roam(&map, None, TICK, now, &ground, &mut rng);
        assert_eq!(camp.pos.xz_distance_to(start), 0.0);
    }

    /// A wanderer's home is where its fight began (so the walk back after a
    /// leash is short), set when it picks a target while idle and never by a
    /// charm ending: a charmed wanderer handed back keeps the home it had
    /// when charmed, wherever its charmer took it (town, usually), and is a
    /// wanderer again. Ground off the roam map never becomes home.
    #[test]
    fn a_wanderers_home_is_where_its_fight_began_and_never_where_a_charm_ended() {
        let (ground, map) = roam_plate();
        let now = Instant::now();
        let first = xz(0.0, 300.0);
        let mut e = wanderer(first, south(), now);
        e.pos = xz(30.0, 320.0);
        e.roam = e.roam.map(|w| Roam {
            goal: Some((60.0, 330.0)),
            pause_until: Some(now),
            ..w
        });
        e.roam_fight_began(&map);
        assert_eq!(e.spawn_pos.xz_distance_to(xz(30.0, 320.0)), 0.0);
        let walk = e.roam.expect("still a wanderer");
        assert!(walk.goal.is_none() && walk.pause_until.is_none());

        // Off the map (off the plate): the old home stays.
        e.pos = xz(900.0, 320.0);
        e.roam_fight_began(&map);
        assert_eq!(e.spawn_pos.xz_distance_to(xz(30.0, 320.0)), 0.0);

        // Charmed at home, walked into town by its charmer, handed back.
        e.pos = xz(30.0, 320.0);
        let mut pet = Entity::from_pet_summon(42, e.pos, e.mob.clone(), now);
        pet.spawn_point_idx = e.spawn_point_idx;
        pet.spawn_pos = e.spawn_pos;
        pet.roam = e.roam;
        pet.charm_expires_at = Some(now);
        pet.pos = xz(2.0, 3.0);
        // A pet never walks its legs.
        let mut rng = rand::rngs::StdRng::seed_from_u64(4);
        pet.tick_roam(&map, None, TICK, now, &ground, &mut rng);
        assert_eq!(pet.pos.xz_distance_to(xz(2.0, 3.0)), 0.0);
        let mut back = Entity::released_from_charm(&pet, now);
        back.turn_on(42, now);
        assert!(back.roam.is_some(), "a wanderer again");
        assert_eq!(
            back.spawn_pos.xz_distance_to(xz(30.0, 320.0)),
            0.0,
            "its home is not the town"
        );

        // A wanderer that takes up its packmate's fight, or one of its
        // kind's (`assist.rs`): chasing, home here, its walk forgotten, and
        // nobody on its hate list (it has noticed them; they have done
        // nothing to it).
        let mut kin = wanderer(first, south(), now);
        kin.pos = xz(12.0, 292.0);
        kin.roam = kin.roam.map(|w| Roam {
            goal: Some((60.0, 330.0)),
            pause_until: Some(now),
            ..w
        });
        kin.help_kin(99, &map, now);
        assert_eq!(kin.target, Some(99));
        assert_eq!(kin.state, EnemyState::Chase);
        assert!(kin.threat.is_empty());
        assert_eq!(kin.spawn_pos.xz_distance_to(xz(12.0, 292.0)), 0.0);
        let walk = kin.roam.expect("still a wanderer");
        assert!(walk.goal.is_none() && walk.pause_until.is_none());
    }

    /// An idle wanderer standing off the roam map (the walk home stops within
    /// a metre of home, which can be the wrong side of a face's edge) steps
    /// onto its home, which is on the map, instead of standing there for
    /// good with every first step refused.
    #[test]
    fn an_idle_wanderer_off_the_map_steps_onto_its_home() {
        let ground = cliff();
        let top = RoamMap::build(&ground, (1000.0, -30.0));
        let mut rng = rand::rngs::StdRng::seed_from_u64(6);
        let now = Instant::now();
        let home = ground.ground_vec(xz(1000.0, -0.5));
        let mut e = wanderer(home, everywhere(), now);
        // Half a metre past the lip, on the face.
        e.pos = ground.ground_vec(xz(1000.0, 0.4));
        assert!(!top.roamable(e.pos.x, e.pos.z));
        e.apply_cc(ActiveCc::new_root(1.0));
        e.tick_roam(&top, None, TICK, now, &ground, &mut rng);
        assert_eq!(e.pos.xz_distance_to(home), 0.0);
        assert!((e.pos.y - 40.0).abs() < 1e-3);
    }

    /// A pack follower keeps to its leader: it stands when close, ambles
    /// after it, runs when it has fallen behind, and picks no legs of its
    /// own. When the straight line to the leader cuts the town it does not
    /// take it (a wolf through the vendors): it walks its own legs for
    /// `PACK_SOLO_SECS` and tries again.
    #[test]
    fn a_follower_keeps_to_its_leader_and_never_cuts_through_the_town() {
        let (ground, map) = roam_plate();
        let mut rng = rand::rngs::StdRng::seed_from_u64(9);
        let now = Instant::now();
        let leader = xz(0.0, 300.0);
        let speed = template().speed * TICK;
        let step_from = |dz: f32, rng: &mut rand::rngs::StdRng| {
            let start = xz(0.0, 300.0 + dz);
            let mut e = wanderer(start, south(), now);
            e.tick_roam(&map, Some(leader), TICK, now, &ground, rng);
            assert!(
                e.roam.expect("a wanderer").goal.is_none(),
                "no leg of its own"
            );
            (e.pos.z - start.z, e.pos.xz_distance_to(start))
        };
        assert_eq!(step_from(3.0, &mut rng).1, 0.0, "close enough: it stands");
        let (dz, amble) = step_from(8.0, &mut rng);
        assert!(dz < 0.0, "toward the leader");
        assert!((amble - speed * roam::ROAM_SPEED_MULT).abs() < 1e-4);
        let (_, run) = step_from(30.0, &mut rng);
        assert!((run - speed).abs() < 1e-4, "fallen behind: it runs");

        // The leader is on the far side of the town, on a plate round it.
        let (tx, tz) = roam::SETTLEMENTS[0];
        let ground = Terrain::from_heights(40, 20.0, [tx, 0.0, tz], 0.0, vec![0.0; 41 * 41])
            .expect("a flat plate round the town");
        let map = RoamMap::build(&ground, (tx, tz));
        let home = Region {
            center: [tx, tz + 300.0],
            ..south()
        };
        let start = xz(tx, tz + 300.0);
        let mut e = wanderer(start, home, now);
        let far_leader = xz(tx, tz - 300.0);
        e.tick_roam(&map, Some(far_leader), TICK, now, &ground, &mut rng);
        let walk = e.roam.expect("a wanderer");
        assert_eq!(e.pos.xz_distance_to(start), 0.0, "not a step toward town");
        let until = walk.solo_until.expect("it walks alone for a while");
        assert!(until > now);
        // Alone, it walks legs of its own, in its region.
        e.tick_roam(&map, Some(far_leader), TICK, now, &ground, &mut rng);
        let goal = e.roam.expect("a wanderer").goal.expect("a leg of its own");
        assert!(home.contains(goal.0, goal.1));
        // And tries its leader again afterwards.
        let later = until + Duration::from_millis(50);
        e.tick_roam(
            &map,
            Some(xz(e.pos.x, e.pos.z + 8.0)),
            TICK,
            later,
            &ground,
            &mut rng,
        );
        let walk = e.roam.expect("a wanderer");
        assert!(walk.solo_until.is_none() && walk.goal.is_none());
    }

    // --- Water (world/water.rs) --------------------------------------------------

    /// The lake of the movement tests: dry ground at 10 m in the west, a bank,
    /// a bed at 4 m under water whose level is 9 m (swimming depth from about
    /// x = -3.7), a face at the east.
    fn lake() -> crate::world::terrain::Terrain {
        let profile = [10.0, 10.0, 9.5, 8.0, 6.0, 4.0, 4.0, 4.0, 4.0, 12.0, 12.0];
        let mut heights = Vec::with_capacity(11 * 11);
        for _ in 0..11 {
            heights.extend_from_slice(&profile);
        }
        let waters = crate::world::water::Waters::new(vec![crate::world::water::Water {
            name: "the test lake".into(),
            center: [0.0, 0.0],
            level: 9.0,
            radius: 10.0,
        }])
        .unwrap();
        crate::world::terrain::Terrain::from_heights(10, 2.0, [0.0; 3], 0.0, heights)
            .unwrap()
            .with_waters(std::sync::Arc::new(waters))
    }

    /// A land mob chasing a swimmer wades and stops where the water deepens:
    /// it never stands in swimming depth, the stuck clock runs there as below
    /// a cliff, so after a second it is evading (the swimmer cannot hurt it),
    /// and after `MOB_STUCK_SECS` it gives the swimmer up. The water is an
    /// escape and never a place to kill from.
    #[test]
    fn a_land_mob_stops_at_swimming_depth_and_evades_there() {
        let t = lake();
        let start = Instant::now();
        let swimmer: EntityId = 1;
        let afloat = Vec3f {
            x: 2.0,
            y: 7.7,
            z: 0.0,
        };
        let shore = Vec3f {
            x: -9.0,
            y: 10.0,
            z: 0.0,
        };
        let mut e = Entity::from_spawn(0, shore, template(), start);
        e.threat.insert(swimmer, 10.0);
        e.target = Some(swimmer);
        e.transition(EnemyState::Chase, start);
        let targets = vec![(swimmer, afloat)];
        let at_shore = until_stuck(&mut e, &targets, &[], &t, start);
        assert!(
            t.float_height(e.pos.x, e.pos.z).is_none() && e.pos.x > -5.5 && e.pos.x < -3.5,
            "it waded in and stopped where the water deepens: {:?}",
            e.pos
        );
        // Ticks at 20 Hz for `secs`, the mob never in swimming depth.
        let run = |e: &mut Entity, secs: f32, from: Instant| {
            let mut now = from;
            for _ in 0..(secs / 0.05).round() as u32 {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                assert!(
                    t.float_height(e.pos.x, e.pos.z).is_none(),
                    "a land mob in swimming depth: {:?}",
                    e.pos
                );
            }
            now
        };
        let now = run(&mut e, crate::world::EVADE_GRACE_SECS + 0.3, at_shore);
        assert!(e.is_evading(now), "held at the shore, it takes no damage");
        run(&mut e, crate::world::MOB_STUCK_SECS, now);
        assert!(
            !matches!(e.state, EnemyState::Chase),
            "it gave the swimmer up: {:?}",
            e.state
        );
    }

    /// A land mob that finds itself in swimming depth (a charm that ended out
    /// in the lake) is set down on the first ground out of swimming depth on
    /// the line to its home, and walks on from there; it used to stand in the
    /// water, held by its own rule, until the stuck clock warped it home. A
    /// pet in the same water is left where it swims, and a mob whose home is
    /// under water too has nowhere to go and is held as before.
    #[test]
    fn a_land_mob_found_in_swimming_depth_is_set_down_ashore() {
        let t = lake();
        let start = Instant::now();
        let home = Vec3f {
            x: -9.0,
            y: 10.0,
            z: 0.0,
        };
        let middle = Vec3f {
            x: 2.0,
            y: 7.7,
            z: 0.0,
        };
        let swimmer = Vec3f {
            x: 4.0,
            y: 7.7,
            z: 3.0,
        };
        let mut mob = Entity::from_spawn(0, home, template(), start);
        mob.pos = middle;
        assert!(t.float_height(mob.pos.x, mob.pos.z).is_some());
        assert!(
            mob.step_on(&t, swimmer, 0.25) != Stride::Held,
            "set ashore, it got on"
        );
        assert!(
            t.float_height(mob.pos.x, mob.pos.z).is_none(),
            "out of swimming depth: {:?}",
            mob.pos
        );
        assert!(
            mob.pos.x < -3.6 && mob.pos.x > -5.1 && mob.pos.z.abs() < 1e-3,
            "at the shore on the line to its home, no further: {:?}",
            mob.pos
        );
        assert!(
            (mob.pos.y - t.ground(mob.pos.x, mob.pos.z)).abs() < 1e-3,
            "standing on the ground there: {:?}",
            mob.pos
        );
        // From the shore it is an ordinary land mob again: a step back at
        // the swimmer is refused where the water deepens.
        let shore = mob.pos;
        for _ in 0..40 {
            mob.step_on(&t, swimmer, 0.25);
            assert!(t.float_height(mob.pos.x, mob.pos.z).is_none());
        }
        assert!(
            mob.pos.xz_distance_to(shore) < 2.0,
            "held at the shore: {:?}",
            mob.pos
        );

        // A pet in the same water swims on.
        let mut pet = Entity::from_spawn(1, home, template(), start);
        pet.owner = Some(7);
        pet.pos = middle;
        pet.step_on(&t, swimmer, 0.25);
        assert!(
            t.float_height(pet.pos.x, pet.pos.z).is_some() && pet.pos.x > 2.0,
            "the pet swam on: {:?}",
            pet.pos
        );

        // A mob whose home is in the water too is held where it is.
        let mut lost = Entity::from_spawn(2, middle, template(), start);
        assert_eq!(lost.step_on(&t, swimmer, 0.25), Stride::Held);
        assert_eq!(
            (lost.pos.x, lost.pos.y, lost.pos.z),
            (middle.x, middle.y, middle.z)
        );
    }

    /// A pet is carried: stepping into swimming depth it rides at the floating
    /// height, where a land mob's step is refused.
    #[test]
    fn a_pet_swims_where_a_land_mob_does_not() {
        let t = lake();
        let start = Instant::now();
        let edge = Vec3f {
            x: -4.0,
            y: 8.0,
            z: 0.0,
        };
        let middle = Vec3f {
            x: 2.0,
            y: 7.7,
            z: 0.0,
        };
        let mut mob = Entity::from_spawn(0, edge, template(), start);
        let mut pet = Entity::from_spawn(1, edge, template(), start);
        pet.owner = Some(7);
        for _ in 0..40 {
            mob.step_on(&t, middle, 0.25);
            pet.step_on(&t, middle, 0.25);
        }
        assert!(
            t.float_height(mob.pos.x, mob.pos.z).is_none(),
            "the mob stays out of swimming depth: {:?}",
            mob.pos
        );
        assert!(
            (pet.pos.x - 2.0).abs() < 0.3 && (pet.pos.y - 7.7).abs() < 1e-3,
            "the pet swam to the middle at the floating height: {:?}",
            pet.pos
        );
    }

    /// A mob held below a player on a crate, a rock or a roof evades from the grace to the
    /// moment it gives up, every tick of it. It circles the thing, and swinging wide at a
    /// corner it runs back in for up to a second with no step refused: in those gaps (a tenth
    /// to a quarter of the hold, by the size of the thing and the mob's speed) it could be hit
    /// from the top at no risk, until 2026-12-22.
    #[test]
    fn a_mob_held_below_a_top_evades_without_a_gap() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let player: EntityId = 1;
        let mut open = Vec::new();
        // A tall thing of any size, and one a jump high (1.2 m, which a mob
        // strikes over) too wide to be struck at in the middle of.
        for (half, top) in [
            (0.5f32, 2.6f32),
            (1.0, 2.6),
            (2.5, 2.6),
            (4.0, 2.6),
            (2.5, 1.2),
            (4.0, 1.2),
        ] {
            for speed in [2.5f32, 3.0, 5.0] {
                for (x, z) in [(8.0f32, 0.0f32), (8.0, 0.7), (6.0, 5.0)] {
                    let mut thing = Prism::rect(-half, -half, half, half, 0.0, top);
                    thing.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                    let t = ground_with(&[thing]);
                    let start = Instant::now();
                    let mut e = chaser(on_plate(x, z), player, start);
                    e.mob.speed = speed;
                    let targets = vec![(
                        player,
                        Vec3f {
                            x: 0.0,
                            y: top,
                            z: 0.0,
                        },
                    )];
                    let mut now = start;
                    let (mut held_for, mut gaps) = (0, 0);
                    while e.state == EnemyState::Chase && now < start + Duration::from_secs(30) {
                        now += Duration::from_millis(50);
                        let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                        if e.is_evading(now) {
                            held_for += 1;
                        } else if held_for > 0 {
                            gaps += 1;
                        }
                    }
                    let what = format!("{half} m by {top}, {speed} m/s, from ({x}, {z})");
                    assert_eq!(e.state, EnemyState::Leash, "{what}: it gives up");
                    assert!(
                        held_for as f32 * 0.05
                            >= crate::world::MOB_STUCK_SECS - crate::world::EVADE_GRACE_SECS - 0.1,
                        "{what}: held only {held_for} ticks"
                    );
                    if gaps > 0 {
                        open.push(format!("{what}: open for {gaps} ticks of its hold"));
                    }
                }
            }
        }
        assert!(open.is_empty(), "{}", open.join("\n"));
    }

    /// A crate, a rock or a roof `half` across, its top a jump up.
    fn top_of(half: f32) -> crate::world::terrain::Terrain {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let mut thing = Prism::rect(-half, -half, half, half, 0.0, PERCH);
        thing.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        ground_with(&[thing])
    }

    const PERCH: f32 = 2.6;

    fn up(x: f32, z: f32) -> Vec3f {
        Vec3f { x, y: PERCH, z }
    }

    /// One more tick of a chase, and whether a blow would land in it: true
    /// from the first step that was held, while the mob chases and does not
    /// evade. Everything a player on a perch can do to a mob below is done in
    /// ticks like these, so their number is the whole of what the perch is
    /// worth: a second (`EVADE_GRACE_SECS`), once.
    fn open_tick(
        e: &mut Entity,
        targets: &[(EntityId, Vec3f)],
        t: &crate::world::terrain::Terrain,
        now: Instant,
        held_yet: &mut bool,
    ) -> bool {
        let _ = e.tick_ai(targets, &[], &[], 0.05, now, t);
        *held_yet |= e.stuck.is_some();
        *held_yet && e.state == EnemyState::Chase && !e.is_evading(now)
    }

    /// The ticks of one second of grace, and two for the edges.
    const GRACE_TICKS: usize = 22;

    /// Two players on one top get one second of grace between them, not one
    /// each time the mob gives up on one of them and turns on the other.
    /// Each turn was a new clock, with a new second in which every blow
    /// landed and put the one given up on back on its list: a mob that never
    /// went home, killed from the rock at no risk (the review of 2026-12-22;
    /// as old as the rule).
    #[test]
    fn two_on_one_top_have_one_second_of_grace_between_them() {
        let t = top_of(2.0);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let targets = vec![(ann, up(-0.8, 0.0)), (bob, up(0.8, 0.3))];
        let start = Instant::now();
        let mut e = chaser(on_plate(8.0, 0.7), ann, start);
        e.threat.insert(bob, 5.0);
        let (mut now, mut held, mut open) = (start, false, 0);
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            if open_tick(&mut e, &targets, &t, now, &mut held) {
                // Both hit it, which puts each back on its list.
                open += 1;
                for who in [ann, bob] {
                    *e.threat.entry(who).or_insert(0.0) += 10.0;
                    *e.aggro.entry(who).or_insert(0.0) += 10.0;
                }
            }
        }
        assert!(held, "it was never held");
        assert!(
            open <= GRACE_TICKS,
            "open to the two of them for {open} ticks"
        );
        assert_eq!(e.state, EnemyState::Leash, "it goes home");
        let took = now.duration_since(start).as_secs_f32();
        assert!(
            took < 2.0 * crate::world::MOB_STUCK_SECS + 4.0,
            "it took {took} s"
        );
    }

    /// Nor is a second had by out-hating each other: each blow that lands in
    /// the second makes the other the target, and the clock that turns with
    /// the mob is not a new one.
    #[test]
    fn a_change_of_target_is_no_second_of_grace() {
        let t = top_of(2.0);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let targets = vec![(ann, up(-0.8, 0.0)), (bob, up(0.8, 0.3))];
        let start = Instant::now();
        let mut e = chaser(on_plate(8.0, 0.7), ann, start);
        e.threat.insert(bob, 5.0);
        let (mut now, mut held, mut open, mut turns) = (start, false, 0, 0);
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let before = e.target;
            if open_tick(&mut e, &targets, &t, now, &mut held) {
                open += 1;
                // Whoever is not its target lands the blow that makes them it.
                let (Some(target), Some(other)) = (
                    e.target,
                    [ann, bob].into_iter().find(|w| Some(*w) != e.target),
                ) else {
                    continue;
                };
                let top = e.threat.get(&target).copied().unwrap_or(0.0);
                e.threat.insert(other, top * 1.5 + 1.0);
            }
            turns += usize::from(before != e.target);
        }
        assert!(turns >= 2, "the test turned it {turns} times");
        assert!(
            open <= GRACE_TICKS,
            "open for {open} ticks over {turns} turns"
        );
        assert_eq!(e.state, EnemyState::Leash, "it goes home");
    }

    /// Round a rock, where a mob going after somebody on top glances off its
    /// side more often than it is stopped by it, there is no way to a free
    /// glance: the next step is held out of it as the last one was, when it
    /// turns on the other one up there, and when its clock has just been put
    /// aside (somebody who came a metre nearer on the ground and then hopped
    /// up). A glance starts no clock of its own, so without that the mob slid
    /// along the rock in the open.
    #[test]
    fn a_mob_glancing_round_a_rock_is_held_out_of_it() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let mut wrong = Vec::new();
        for (sides, wide, put_aside) in [5usize, 8, 12, 16].iter().flat_map(|&s| {
            [2.0f32, 3.0, 5.0]
                .iter()
                .flat_map(move |&w| [(s, w, false), (s, w, true)])
        }) {
            let mut rock = Prism::round(0.0, 0.0, wide, sides, 0.0, PERCH);
            rock.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            let t = ground_with(&[rock]);
            let start = Instant::now();
            let mut e = chaser(on_plate(wide + 5.0, 0.7), ann, start);
            e.threat.insert(bob, 5.0);
            let (mut now, mut held, mut open, mut turns) = (start, false, 0, 0);
            for tick in 0..400 {
                now += Duration::from_millis(50);
                // Both go round the top, a third of a turn apart.
                let turned = tick as f32 * 0.05;
                let r = wide * 0.6;
                let at = |by: f32| up(r * (turned + by).cos(), r * (turned + by).sin());
                let targets = vec![(ann, at(0.0)), (bob, at(2.1))];
                open += usize::from(open_tick(&mut e, &targets, &t, now, &mut held));
                if e.state != EnemyState::Chase {
                    break;
                }
                if !held || tick % 10 != 0 {
                    continue;
                }
                turns += 1;
                if put_aside {
                    // As coming a metre nearer leaves it.
                    e.put_clock_aside(now);
                } else {
                    // Every half second the one it is not after makes more of
                    // a nuisance of themselves (a pet's owner, a taunt).
                    let (now_on, other) = if e.target == Some(ann) {
                        (ann, bob)
                    } else {
                        (bob, ann)
                    };
                    let most = e.threat.get(&now_on).copied().unwrap_or(0.0);
                    e.threat.insert(other, most * 1.5 + 1.0);
                }
            }
            // (Putting the clock aside costs the tick it is done in, while the
            // second lasts: two of them here.)
            let worth = GRACE_TICKS + if put_aside { 2 } else { 0 };
            if open > worth || turns < 5 {
                wrong.push(format!(
                    "{sides} sides, {wide} m, put aside {put_aside}: open {open} ticks over \
                     {turns} turns"
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// As `open_tick`, counted from the first step that something turned aside
    /// (`touched`), whatever the mob made of it: from there on somebody out of
    /// its reach is striking it at no risk.
    fn open_since_touched(
        e: &mut Entity,
        targets: &[(EntityId, Vec3f)],
        t: &crate::world::terrain::Terrain,
        now: Instant,
        touched: &mut bool,
    ) -> bool {
        let straight = e
            .target
            .and_then(|id| target_pos(targets, id))
            .map(|at| e.pos.step_toward(at, e.mob.speed * 0.05));
        let _ = e.tick_ai(targets, &[], &[], 0.05, now, t);
        let chases = e.state == EnemyState::Chase;
        *touched |= chases && straight.is_some_and(|s| e.pos.xz_distance_to(s) > 1e-3);
        *touched && chases && !e.is_evading(now)
    }

    /// Somebody who walks a little ahead of a mob on the rock it runs round,
    /// or on the wall it runs along, is out of its reach from the first step
    /// that thing turns aside, though none is ever stopped: the mob has its
    /// one second, evades and goes home. (Only a stopped step asked whether
    /// they could be got to. It ran after them for good, open to them and to
    /// everybody up there with them; the review of 2026-12-23, as old as the
    /// rule.)
    #[test]
    fn a_mob_led_along_from_a_top_is_held_from_the_first_touch() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let ann: EntityId = 1;
        let standable = |mut thing: Prism| {
            thing.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            ground_with(&[thing])
        };
        // A low rock ten metres across: she keeps this many degrees ahead of
        // the mob. A wall: this many metres.
        let rock = |sides| standable(Prism::round(0.0, 0.0, 5.0, sides, 0.0, 1.2));
        let on_rock = |mob: Vec3f, ahead: f32| {
            let at = mob.z.atan2(mob.x) + ahead.to_radians();
            Vec3f {
                x: 3.9 * at.cos(),
                y: 1.2,
                z: 3.9 * at.sin(),
            }
        };
        let wall = standable(Prism::rect(-0.3, -39.0, 0.3, 39.0, 0.0, 3.0));
        let on_wall = |mob: Vec3f, ahead: f32| Vec3f {
            x: 0.0,
            y: 3.0,
            z: (mob.z + ahead).min(38.5),
        };
        type Leads<'a> = &'a dyn Fn(Vec3f, f32) -> Vec3f;
        let (twelve, thirty) = (rock(12), rock(30));
        let grounds: [(
            &str,
            &crate::world::terrain::Terrain,
            Leads,
            Vec3f,
            [f32; 4],
        ); 3] = [
            (
                "a rock of twelve sides",
                &twelve,
                &on_rock,
                on_plate(12.0, 0.7),
                [25.0, 40.0, 55.0, 70.0],
            ),
            (
                "a round rock",
                &thirty,
                &on_rock,
                on_plate(12.0, 0.7),
                [25.0, 40.0, 55.0, 70.0],
            ),
            (
                "a wall",
                &wall,
                &on_wall,
                on_plate(3.0, -24.0),
                [1.0, 2.0, 4.0, 8.0],
            ),
        ];
        let mut wrong = Vec::new();
        for (what, t, leads, from, by) in grounds {
            for (ahead, speed) in by.iter().flat_map(|&a| [1.8f32, 3.0, 4.5].map(|s| (a, s))) {
                let start = Instant::now();
                let mut e = chaser(from, ann, start);
                e.mob.speed = speed;
                let (mut now, mut touched, mut open) = (start, false, 0);
                while e.state == EnemyState::Chase && now < start + Duration::from_secs(30) {
                    now += Duration::from_millis(50);
                    let targets = vec![(ann, leads(e.pos, ahead))];
                    open += usize::from(open_since_touched(&mut e, &targets, t, now, &mut touched));
                }
                let took = now.duration_since(start).as_secs_f32();
                if !touched || open > GRACE_TICKS || e.state != EnemyState::Leash {
                    wrong.push(format!(
                        "{what}, {ahead} ahead of one at {speed} m/s: touched {touched}, open \
                         {open} ticks, {:?} after {took} s",
                        e.state
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// And from the step down off a ledge, whose side it slides clear of, as
    /// from any other that something turns aside.
    #[test]
    fn a_mob_led_down_off_a_ledge_is_held_from_there() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let floor = |x0: f32, z0: f32, x1: f32, z1: f32, top: f32| {
            let mut p = Prism::rect(x0, z0, x1, z1, 0.0, top);
            p.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            p
        };
        // She walks along the top of a long wall, a good way off the ledge.
        let t = ground_with(&[
            floor(-39.0, -0.3, 39.0, 0.3, 3.0),
            floor(-38.0, 9.0, -30.0, 15.0, 1.0),
        ]);
        let ann: EntityId = 1;
        for speed in [1.8f32, 3.0, 4.5] {
            let start = Instant::now();
            let ledge = Vec3f {
                y: 1.0,
                ..on_plate(-34.0, 9.5)
            };
            let mut e = chaser(ledge, ann, start);
            e.mob.speed = speed;
            let (mut now, mut down, mut open) = (start, 0, 0);
            while down < 80 {
                now += Duration::from_millis(50);
                let her = Vec3f {
                    y: 3.0,
                    ..on_plate(e.pos.x + 12.0, 0.0)
                };
                let _ = e.tick_ai(&[(ann, her)], &[], &[], 0.05, now, &t);
                assert_eq!(e.state, EnemyState::Chase);
                assert!(now < start + Duration::from_secs(9), "it stayed up there");
                if e.pos.y < 0.5 {
                    down += 1;
                    open += usize::from(!e.is_evading(now));
                }
            }
            assert!(
                e.pos.z > 1.0,
                "{speed} m/s: at the wall already: {:?}",
                e.pos
            );
            assert!(open <= GRACE_TICKS, "{speed} m/s: open for {open} ticks");
        }
    }

    /// A player who walks nearer along a wide top makes no progress for the
    /// mob below: the distance grows smaller and the mob is no closer to a
    /// way up. (Each metre cleared the clock, and the next held step began
    /// one with its own second.)
    #[test]
    fn a_target_walking_a_top_is_no_progress() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let ann: EntityId = 1;
        // Out of reach over its head, and only a jump up but too far in from
        // the edge to be struck at, how far along it she comes.
        for (top, near) in [(PERCH, 3.4f32), (1.2, 2.8)] {
            let mut thing = Prism::rect(-4.0, -4.0, 4.0, 4.0, 0.0, top);
            thing.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            let t = ground_with(&[thing]);
            let start = Instant::now();
            let mut e = chaser(on_plate(9.0, 0.7), ann, start);
            let (mut now, mut held, mut open, mut x) = (start, false, 0, -3.4f32);
            while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
                now += Duration::from_millis(50);
                // A metre a second toward the side the mob is at.
                if held {
                    x = (x + 0.05).min(near);
                }
                let targets = vec![(ann, Vec3f { x, y: top, z: 0.0 })];
                open += usize::from(open_tick(&mut e, &targets, &t, now, &mut held));
            }
            assert!(x > 0.0, "the target walked to {x}");
            assert!(open <= GRACE_TICKS, "{top} m up: open for {open} ticks");
            assert_eq!(e.state, EnemyState::Leash, "{top} m up: it goes home");
        }
    }

    /// Behind a fence it cannot pass, the same walk toward it: the clock is
    /// put aside at each metre (the mob may yet find its way round), what each
    /// clock used of the second is used, and with the fence in front of it a
    /// mob is held whether or not the step it takes meets it.
    #[test]
    fn a_metre_nearer_behind_a_fence_is_no_second_of_grace() {
        use crate::world::obstacles::Prism;
        // A pen ten metres square with no gate.
        let t = ground_with(&[
            Prism::rect(-5.5, -5.5, 5.5, -5.0, 0.0, 3.0),
            Prism::rect(-5.5, 5.0, 5.5, 5.5, 0.0, 3.0),
            Prism::rect(-5.5, -5.0, -5.0, 5.0, 0.0, 3.0),
            Prism::rect(5.0, -5.0, 5.5, 5.0, 0.0, 3.0),
        ]);
        let ann: EntityId = 1;
        let start = Instant::now();
        let mut e = chaser(on_plate(12.0, 0.7), ann, start);
        let (mut now, mut held, mut open, mut x) = (start, false, 0, -4.0f32);
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            if held {
                x = (x + 0.05).min(2.5);
            }
            let targets = vec![(ann, on_plate(x, 0.0))];
            open += usize::from(open_tick(&mut e, &targets, &t, now, &mut held));
        }
        assert!(x > 0.0, "the target walked to {x}");
        assert!(open <= GRACE_TICKS, "open for {open} ticks");
        assert_eq!(e.state, EnemyState::Leash, "it goes home");
    }

    /// A root on a mob held below its target is no way to open it: the clock
    /// runs on through the root, so it evades from the end of its second and
    /// gives up in its time. (Cleared by the root, as it was, the mob took
    /// every blow from the top of the crate for the fifteen seconds of it,
    /// and had a new second when it ended.) A mob rooted anywhere else takes
    /// its blows as before: root and nuke is fair in the open, where the mob
    /// is on its way.
    #[test]
    fn a_root_does_not_open_a_mob_held_below_its_target() {
        let t = top_of(1.0);
        let ann: EntityId = 1;
        let targets = vec![(ann, up(0.0, 0.0))];
        let start = Instant::now();
        let mut e = chaser(on_plate(8.0, 0.7), ann, start);
        let (mut now, mut held, mut open) = (start, false, 0);
        let mut held_at = None;
        let mut rooted = false;
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            open += usize::from(open_tick(&mut e, &targets, &t, now, &mut held));
            if held && held_at.is_none() {
                held_at = Some(now);
            }
            // Half a second into its second, the root.
            if !rooted && held_at.is_some_and(|at| now.duration_since(at).as_secs_f32() >= 0.5) {
                rooted = true;
                e.apply_cc(ActiveCc {
                    kind: CcKind::Root,
                    remaining: 15.0,
                });
            }
        }
        assert!(rooted);
        assert!(open <= GRACE_TICKS, "open for {open} ticks");
        assert_eq!(e.state, EnemyState::Leash, "it gives up, rooted or not");
        let took = now.duration_since(held_at.unwrap()).as_secs_f32();
        assert!(
            took <= crate::world::MOB_STUCK_SECS + 0.2,
            "it gave up {took} s after it was held"
        );

        // In the open: rooted on its way to a target it could reach, it is
        // hit all through the root.
        let t = ground_with(&[]);
        let targets = vec![(ann, on_plate(-12.0, 0.0))];
        let mut e = chaser(on_plate(8.0, 0.0), ann, start);
        e.apply_cc(ActiveCc {
            kind: CcKind::Root,
            remaining: 15.0,
        });
        let mut now = start;
        for _ in 0..200 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(!e.is_evading(now), "a mob rooted in the open evades");
        }

        // And one that had only bumped something when the root took it (its
        // clock no word about its target) is hit through the root too.
        let mut e = chaser(on_plate(8.0, 0.0), ann, start);
        e.stuck = Some(StuckClock {
            since: start,
            goal: Some(ann),
            start_dist: 20.0,
            last_refused: start,
        });
        e.apply_cc(ActiveCc {
            kind: CcKind::Root,
            remaining: 15.0,
        });
        let mut now = start;
        for _ in 0..200 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(
                !e.is_evading(now),
                "a mob that bumped a tree evades through a root"
            );
        }
    }

    /// One more tick of a fight in which the mob may be in reach of its
    /// target now and then: whether a blow would land in it (`open_tick`
    /// counts a chase alone), and whether the mob swung.
    fn fight_tick(
        e: &mut Entity,
        targets: &[(EntityId, Vec3f)],
        t: &crate::world::terrain::Terrain,
        now: Instant,
        held_yet: &mut bool,
    ) -> (bool, bool) {
        let events = e.tick_ai(targets, &[], &[], 0.05, now, t);
        *held_yet |= e.stuck.is_some();
        let fighting = matches!(e.state, EnemyState::Chase | EnemyState::Attack);
        (
            *held_yet && fighting && !e.is_evading(now),
            events.hit.is_some(),
        )
    }

    /// Where somebody up on a thing `half` across is who stands `off` metres
    /// in from the side the mob is at.
    fn in_from(mob: Vec3f, half: f32, off: f32, y: f32) -> Vec3f {
        // Through the point of its edge that is nearest to the mob.
        let edge = (mob.x.clamp(-half, half), mob.z.clamp(-half, half));
        let (dx, dz) = (edge.0 - mob.x, edge.1 - mob.z);
        let k = off / (dx * dx + dz * dz).sqrt().max(1e-3);
        Vec3f {
            x: (mob.x + dx * k).clamp(-half, half),
            y,
            z: (mob.z + dz * k).clamp(-half, half),
        }
    }

    /// A crate just low enough for a mob beside it to strike over its edge.
    const LOW: f32 = 1.4;

    /// One `half` across, at the end of a lane too narrow for a mob to turn
    /// aside in: it stays where the lane meets the crate.
    fn low_top(half: f32) -> crate::world::terrain::Terrain {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let mut thing = Prism::rect(-half, -half, half, half, 0.0, LOW);
        thing.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        ground_with(&[
            thing,
            Prism::rect(half, 0.45, half + 9.0, 0.75, 0.0, 4.0),
            Prism::rect(half, -0.75, half + 9.0, -0.45, 0.0, 4.0),
        ])
    }

    /// Stepping within the mob's reach and hopping out again before it can
    /// swing is no way to a second of grace. (The step into its attack put the
    /// clock away, and a mob does not swing in the tick it takes that step.
    /// From a crate 1.4 m high, somebody in its reach for one tick in every
    /// eighteen kept it open to everyone up there for good: no swing at
    /// anybody, and it never went home. The review of 2026-12-23; as old as
    /// the rule.)
    #[test]
    fn a_touch_of_its_reach_is_no_second_of_grace() {
        let (half, ann) = (3.0f32, 1);
        let t = low_top(half);
        let start = Instant::now();
        let mut e = chaser(on_plate(9.0, 0.0), ann, start);
        let (mut now, mut held, mut open) = (start, false, 0);
        let (mut touches, mut swings, mut beat) = (0, 0, 0usize);
        let mut held_at = None;
        while matches!(e.state, EnemyState::Chase | EnemyState::Attack)
            && now < start + Duration::from_secs(60)
        {
            now += Duration::from_millis(50);
            // In for a tick, off again on a jump's arc at a run, and back.
            let (off, up) = match beat {
                _ if !held => (2.0, 0.0),
                0 => (1.10, 0.0),
                1..=13 => {
                    let s = beat as f32 * 0.05;
                    let far = 1.35 + 0.15 * (beat - 1) as f32;
                    (far.min(1.9), 7.0 * s - 10.0 * s * s)
                }
                n => (1.9 - 0.25 * (n - 14) as f32, 0.0),
            };
            let targets = vec![(ann, in_from(e.pos, half, off, LOW + up))];
            let (blow, swung) = fight_tick(&mut e, &targets, &t, now, &mut held);
            open += usize::from(blow);
            swings += usize::from(swung);
            touches += usize::from(e.state == EnemyState::Attack);
            if held {
                held_at.get_or_insert(now);
                beat = (beat + 1) % 18;
            }
        }
        assert_eq!(swings, 0, "the test means her never to be swung at");
        assert!(touches >= 5, "she was in its reach {touches} times");
        assert!(
            open <= GRACE_TICKS,
            "open for {open} ticks over {touches} touches of its reach"
        );
        assert_eq!(e.state, EnemyState::Leash, "it gives up and goes home");
        let took = now.duration_since(held_at.unwrap()).as_secs_f32();
        assert!(
            took <= crate::world::MOB_STUCK_SECS + 0.2,
            "it gave up {took} s after it was held"
        );
    }

    /// Nor when a stun lands in the tick she is there: it stands in its attack
    /// for the length of it with her gone from its reach, and is as held as it
    /// was.
    #[test]
    fn a_stun_in_the_tick_of_a_touch_does_not_open_it() {
        let (half, ann) = (3.0f32, 1);
        let t = low_top(half);
        for cc in [ActiveCc::new_stun(3.0), ActiveCc::new_mez(12.0)] {
            let start = Instant::now();
            let mut e = chaser(on_plate(9.0, 0.0), ann, start);
            let (mut now, mut held, mut open) = (start, false, 0);
            let (mut beat, mut landed) = (0u32, false);
            while matches!(e.state, EnemyState::Chase | EnemyState::Attack)
                && now < start + Duration::from_secs(60)
            {
                now += Duration::from_millis(50);
                beat += u32::from(held);
                // Half a second into the hold she is in its reach for a tick.
                let off = if beat == 10 { 1.10 } else { 2.0 };
                if beat == 11 && !landed {
                    assert_eq!(e.state, EnemyState::Attack, "she touched its reach");
                    landed = true;
                    e.apply_cc(cc.clone());
                }
                let targets = vec![(ann, in_from(e.pos, half, off, LOW))];
                let (blow, swung) = fight_tick(&mut e, &targets, &t, now, &mut held);
                assert!(!swung, "the test means her never to be swung at");
                open += usize::from(blow);
            }
            assert!(landed);
            assert!(open <= GRACE_TICKS, "{cc:?}: open for {open} ticks");
            assert_eq!(e.state, EnemyState::Leash, "{cc:?}: it goes home");
        }
    }

    /// Nor is stepping in and out of its reach from one tick to the next a way
    /// to stand beside a mob and never be swung at. (It took a tick to turn
    /// to its attack and a tick to turn back to the chase, and did nothing in
    /// either: in for one and out for the next, it neither stepped nor swung
    /// nor was held, for good. A bard whose song runs them four tenths of a
    /// metre a tick can do that on open ground.)
    #[test]
    fn a_mob_danced_in_and_out_of_reach_still_comes_on() {
        let ann: EntityId = 1;
        let t = ground_with(&[]);
        let start = Instant::now();
        let mut e = chaser(on_plate(8.0, 0.0), ann, start);
        let reach = e.melee_range();
        let mut now = start;
        // In for a tick and out for one, between two spots of the ground.
        let (near, far) = (8.0 - reach + 0.02, 8.0 - reach * 1.2 - 0.02);
        let mut swung = None;
        for tick in 0..100 {
            now += Duration::from_millis(50);
            let at = if tick % 2 == 0 { near } else { far };
            let events = e.tick_ai(&[(ann, on_plate(at, 0.0))], &[], &[], 0.05, now, &t);
            if events.hit.is_some() {
                swung = Some(tick);
                break;
            }
        }
        assert!(
            swung.is_some_and(|tick| tick <= 10),
            "it swung at {swung:?}, standing at {:?}",
            e.pos
        );
    }

    /// The same dance from the edge of a low crate is worth the second any
    /// other hold is.
    #[test]
    fn a_dance_at_the_edge_of_its_reach_is_worth_one_second() {
        let (half, ann) = (3.0f32, 1);
        let t = low_top(half);
        let start = Instant::now();
        let mut e = chaser(on_plate(9.0, 0.0), ann, start);
        let mut now = start;
        // At the edge until it swings at her.
        loop {
            now += Duration::from_millis(50);
            let targets = vec![(ann, in_from(e.pos, half, 0.9, LOW))];
            let events = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            if events.hit.is_some() {
                break;
            }
            assert!(now < start + Duration::from_secs(20), "it never swung");
        }
        // Then out of it for a tick and in for a tick, until it gives up.
        let (swung_at, mut held, mut open) = (now, false, 0usize);
        for tick in 0.. {
            now += Duration::from_millis(50);
            let off = if tick % 2 == 0 { 2.2 } else { 0.9 };
            let targets = vec![(ann, in_from(e.pos, half, off, LOW))];
            let (blow, swung) = fight_tick(&mut e, &targets, &t, now, &mut held);
            assert!(!swung, "the test means her never to be hit");
            if !matches!(e.state, EnemyState::Chase | EnemyState::Attack) {
                break;
            }
            open += usize::from(blow);
            assert!(
                now < swung_at + Duration::from_secs(60),
                "open for {open} ticks and still there"
            );
        }
        assert!(open <= GRACE_TICKS, "open for {open} ticks");
    }

    /// Somebody who comes into the open for a tick and is gone again opens a
    /// mob to nobody: it would be struck in just those ticks, by everyone, and
    /// have none of them to get anywhere in. It is open to them half a second
    /// after it was last held (`EVADE_REFUSAL_RECENT_SECS`), as it is when
    /// it comes round the end of a wall. (A swimmer dipping in and out of
    /// where a mob can wade to, with the mob behind her on the shore.)
    #[test]
    fn a_dip_into_the_open_is_no_open_mob() {
        let ann: EntityId = 1;
        let t = top_of(1.0);
        // The mob on its feet, rooted, and stunned; and how long she is down.
        for (what, cc) in [
            ("walking", None),
            ("rooted", Some(ActiveCc::new_root(60.0))),
            ("stunned", Some(ActiveCc::new_stun(60.0))),
        ] {
            for dip in [1usize, 4, 9] {
                let start = Instant::now();
                let mut e = chaser(on_plate(8.0, 0.7), ann, start);
                let (mut now, mut held, mut open) = (start, false, 0);
                let on_top = vec![(ann, up(0.0, 0.0))];
                while !e.is_evading(now) {
                    now += Duration::from_millis(50);
                    let _ = open_tick(&mut e, &on_top, &t, now, &mut held);
                    assert!(now < start + Duration::from_secs(20), "never held");
                }
                if let Some(cc) = cc.clone() {
                    e.apply_cc(cc);
                }
                for tick in 0..400usize {
                    now += Duration::from_millis(50);
                    // Down for `dip` ticks of every twenty, five metres off on
                    // the side the mob is at.
                    let side = if e.pos.x.abs() >= e.pos.z.abs() {
                        (e.pos.x.signum(), 0.0)
                    } else {
                        (0.0, e.pos.z.signum())
                    };
                    let down = on_plate(e.pos.x + 5.0 * side.0, e.pos.z + 5.0 * side.1);
                    let targets = if tick % 20 < dip {
                        vec![(ann, down)]
                    } else {
                        on_top.clone()
                    };
                    let blow = open_tick(&mut e, &targets, &t, now, &mut held);
                    if e.state != EnemyState::Chase {
                        break;
                    }
                    open += usize::from(blow);
                }
                assert_eq!(
                    open, 0,
                    "{what}, down for {dip} ticks of twenty: open for {open} ticks"
                );
            }
        }
    }

    /// A swing at them is what gives a mob its second back: somebody on a low
    /// crate who steps to its edge to fight is struck at there and may strike
    /// back, and the mob does not go home. They never get more for a swing
    /// than they would on the ground, where a mob is open from one of its
    /// swings to the next.
    #[test]
    fn a_swing_is_worth_a_second() {
        let (half, ann) = (3.0f32, 1);
        let t = low_top(half);
        let start = Instant::now();
        let mut e = chaser(on_plate(9.0, 0.0), ann, start);
        let (mut now, mut held, mut open) = (start, false, 0);
        let (mut swings, mut away) = (0usize, 0u32);
        for _ in 0..1_200 {
            now += Duration::from_millis(50);
            // At the edge until it has swung at her, then back for three
            // seconds.
            let off = if held && away == 0 { 0.9 } else { 2.2 };
            let targets = vec![(ann, in_from(e.pos, half, off, LOW))];
            let (blow, swung) = fight_tick(&mut e, &targets, &t, now, &mut held);
            open += usize::from(blow);
            away = away.saturating_sub(1);
            if swung {
                swings += 1;
                away = 60;
                assert!(!e.is_evading(now), "it evades as it swings");
            }
            assert!(
                matches!(e.state, EnemyState::Chase | EnemyState::Attack),
                "it gave up on somebody it is fighting"
            );
        }
        let between = (e.attack_interval() * 20.0) as usize;
        assert!(swings >= 10, "it swung {swings} times");
        assert!(
            open >= swings * 15 && open <= swings * between + GRACE_TICKS,
            "open for {open} ticks over {swings} swings"
        );
    }

    /// Nor do a stun or a mez open a mob held below its target. (It took no
    /// step while it stood frozen, so half a second in it was no longer held
    /// "lately", and no longer giving up: a Shield Bash in the grace second
    /// was worth three more, three Warriors taking turns kept it open for
    /// good, and so did an Enchanter whose next Mesmerize landed with the blow
    /// that broke the last. The review of 2026-12-23; as old as the rule.)
    #[test]
    fn a_stun_or_a_mez_does_not_open_a_mob_held_below_its_target() {
        let ann: EntityId = 1;
        let t = top_of(1.0);
        let targets = vec![(ann, up(0.0, 0.0))];
        let mut wrong = Vec::new();
        // What it is, how often one of them has it ready, how many of them,
        // and how long into the hold the first one lands.
        for (what, cc, every, hands, after) in [
            ("a stun", ActiveCc::new_stun(3.0), 8.0f32, 1usize, 0.9f32),
            ("three stunning", ActiveCc::new_stun(3.0), 8.0, 3, 0.9),
            ("three stunning", ActiveCc::new_stun(3.0), 8.0, 3, 0.0),
            ("a mez", ActiveCc::new_mez(12.0), 12.0, 1, 0.9),
            ("two mezzing", ActiveCc::new_mez(12.0), 12.0, 2, 0.5),
        ] {
            let start = Instant::now();
            let mut e = chaser(on_plate(8.0, 0.7), ann, start);
            let (mut now, mut held, mut open, mut landed) = (start, false, 0, 0);
            let mut held_at = None;
            let mut ready = vec![start; hands];
            while e.state == EnemyState::Chase && now < start + Duration::from_secs(90) {
                now += Duration::from_millis(50);
                // What they do comes before what it does in a tick, and none
                // of it touches a mob that evades: a blow, which ends a mez
                // and waits for the next one to be ready, and that.
                let since = held_at.map_or(-1.0, |at| now.duration_since(at).as_secs_f32());
                if since >= 0.0 && !e.is_evading(now) {
                    let next = ready.iter_mut().find(|r| **r <= now);
                    if !e.is_mezzed() || next.is_some() {
                        open += 1;
                        e.clear_mez();
                        if let Some(next) = next.filter(|_| since >= after && !e.is_stunned()) {
                            *next = now + Duration::from_secs_f32(every);
                            e.apply_cc(cc.clone());
                            landed += 1;
                        }
                    }
                }
                let _ = open_tick(&mut e, &targets, &t, now, &mut held);
                if held {
                    held_at.get_or_insert(now);
                }
            }
            let took = held_at.map_or(0.0, |at| now.duration_since(at).as_secs_f32());
            if landed == 0 {
                wrong.push(format!("{what} from {after} s in: none landed"));
            }
            if open > GRACE_TICKS
                || e.state != EnemyState::Leash
                || took > crate::world::MOB_STUCK_SECS + 0.2
            {
                wrong.push(format!(
                    "{what} from {after} s in: struck in {open} ticks, {landed} landed, {:?} \
                     after {took:.1} s",
                    e.state
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// In the open a stun, a mez and a root are what they are anywhere,
    /// whatever the mob had bumped on its way when they landed.
    #[test]
    fn a_mob_frozen_on_its_way_to_somebody_is_open() {
        use crate::world::obstacles::Prism;
        let ann: EntityId = 1;
        let t = ground_with(&[Prism::rect(5.0, -0.3, 5.6, 0.3, 0.0, 3.0)]);
        let targets = vec![(ann, on_plate(-12.0, 0.0))];
        for cc in [
            ActiveCc::new_stun(12.0),
            ActiveCc::new_mez(12.0),
            ActiveCc::new_root(12.0),
        ] {
            let start = Instant::now();
            let mut e = chaser(on_plate(8.0, 0.0), ann, start);
            let mut now = until_stuck(&mut e, &targets, &[], &t, start);
            e.apply_cc(cc.clone());
            for _ in 0..230 {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                assert!(!e.is_evading(now), "{cc:?}: it evades in the open");
                assert_eq!(e.state, EnemyState::Chase, "{cc:?}: it gave up");
            }
        }
    }

    /// Whether a mob can get to somebody is asked of where they are now, and
    /// of who it is after now, though a root keeps it from taking a step: it
    /// is open to them half a second after it was last held out from anybody.
    /// (The word of its last step stood for as long as the root did. A
    /// Druid's root on a wolf below their rock, and they jumped down to shoot
    /// it: it evaded, and gave them up eight seconds on; the same for the
    /// tank who came for it, and for the next on its list.)
    #[test]
    fn a_rooted_mob_is_open_to_who_comes_into_the_open() {
        let t = top_of(1.0);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        for case in ["she comes down", "a tank comes", "the next on its list"] {
            let start = Instant::now();
            let mut e = chaser(on_plate(8.0, 0.7), ann, start);
            let (mut now, mut held) = (start, false);
            let mut held_at = None;
            let mut rooted = false;
            // Ann on the rock, until the mob has evaded for a second.
            let on_top = vec![(ann, up(0.0, 0.0))];
            while held_at.is_none_or(|at| now < at + Duration::from_secs(2)) {
                now += Duration::from_millis(50);
                let _ = open_tick(&mut e, &on_top, &t, now, &mut held);
                if held {
                    let at: Instant = *held_at.get_or_insert(now);
                    if !rooted && now >= at + Duration::from_millis(500) {
                        rooted = true;
                        e.apply_cc(ActiveCc::new_root(20.0));
                    }
                }
                assert!(now < start + Duration::from_secs(20), "never held");
            }
            assert!(
                e.is_evading(now) && e.is_rooted(),
                "{case}: held up to here"
            );
            // Ten metres off on the side it is at, nothing between them.
            let (dx, dz) = if e.pos.x.abs() >= e.pos.z.abs() {
                (10.0 * e.pos.x.signum(), 0.0)
            } else {
                (0.0, 10.0 * e.pos.z.signum())
            };
            let open_ground = on_plate(e.pos.x + dx, e.pos.z + dz);
            let targets = match case {
                "she comes down" => vec![(ann, open_ground)],
                _ => vec![(ann, up(0.0, 0.0)), (bob, open_ground)],
            };
            e.threat
                .insert(bob, if case == "a tank comes" { 1_000.0 } else { 1.0 });
            let who = if case == "she comes down" { ann } else { bob };
            let mut after = 0;
            while e.is_rooted() {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                assert_eq!(e.state, EnemyState::Chase, "{case}: it gave up on {who}");
                if e.target == Some(who) {
                    after += 1;
                    assert!(
                        after <= 11 || !e.is_evading(now),
                        "{case}: it evades somebody in the open, {after} ticks after it turned \
                         to them"
                    );
                }
            }
            assert!(after > 100, "{case}: it was after them for {after} ticks");
        }
    }

    /// What it had used of its second stays used through a root, however long
    /// she stands in the open meanwhile: up on her rock again she has none.
    #[test]
    fn a_long_root_gives_no_second_back() {
        let t = top_of(1.0);
        let ann: EntityId = 1;
        let start = Instant::now();
        let mut e = chaser(on_plate(8.0, 0.7), ann, start);
        let (mut now, mut held) = (start, false);
        let on_top = vec![(ann, up(0.0, 0.0))];
        while !e.is_evading(now) {
            now += Duration::from_millis(50);
            let _ = open_tick(&mut e, &on_top, &t, now, &mut held);
            assert!(now < start + Duration::from_secs(20), "never held");
        }
        e.apply_cc(ActiveCc::new_root(20.0));
        let out = |v: f32| v + 10.0 * v.signum();
        let down = vec![(ann, on_plate(out(e.pos.x), out(e.pos.z)))];
        for _ in 0..200 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&down, &[], &[], 0.05, now, &t);
        }
        assert!(e.is_rooted() && !e.is_evading(now), "open to her out there");
        for tick in 0..60 {
            now += Duration::from_millis(50);
            let blow = open_tick(&mut e, &on_top, &t, now, &mut held);
            assert!(!blow, "open {tick} ticks after she was up again");
        }
    }

    /// A tree bumped in a chase costs a mob that half second and no more,
    /// though there is always another tree between it and somebody running
    /// through a wood. (Every free step with a tree somewhere ahead counted as
    /// held once one had been: it evaded for seven seconds, in full stride,
    /// and then gave up.)
    #[test]
    fn a_mob_running_through_a_wood_is_open() {
        use crate::world::obstacles::Prism;
        let ann: EntityId = 1;
        let trunks: Vec<Prism> = (0..9)
            .map(|k| Prism::round(-32.0 + 8.0 * k as f32, 0.0, 0.35, 6, 0.0, 6.0))
            .collect();
        let t = ground_with(&trunks);
        for speed in [3.0f32, 3.6, 4.5] {
            let start = Instant::now();
            let mut e = chaser(on_plate(-38.0, 0.0), ann, start);
            e.mob.speed = speed;
            let mut now = start;
            let (mut evading, mut ticks, mut bumps) = (0, 0, 0);
            for tick in 0..260 {
                now += Duration::from_millis(50);
                let targets = vec![(ann, on_plate(-28.0 + 0.25 * tick as f32, 0.3))];
                let before = e.stuck.map(|c| c.last_refused);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                if e.state != EnemyState::Chase {
                    break;
                }
                ticks += 1;
                evading += usize::from(e.is_evading(now));
                bumps += usize::from(before != e.stuck.map(|c| c.last_refused));
            }
            assert!(bumps > 0, "{speed} m/s: it met no tree");
            assert!(ticks > 150, "{speed} m/s: {ticks} ticks");
            assert!(
                evading * 10 <= ticks * 3,
                "{speed} m/s: evading for {evading} of {ticks} ticks"
            );
        }
    }

    /// Nor does a tree it bumped on the way to one of them count against
    /// whoever it turns on next, taken off her, left by her death or by its
    /// giving up on her. (Her clock went with it as if she had stood on a
    /// rock, and then every tree between it and the next one held it: two
    /// people on open ground in a wood could not strike the mob that ran after
    /// them; the review of 2026-12-23.)
    #[test]
    fn a_tree_on_the_way_to_one_is_nothing_to_the_next() {
        use crate::world::obstacles::Prism;
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Turn {
            Hate,
            Death,
            GivesUp,
        }
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let trunks: Vec<Prism> = (0..9)
            .map(|k| Prism::round(-32.0 + 8.0 * k as f32, 0.0, 0.35, 6, 0.0, 6.0))
            .collect();
        let t = ground_with(&trunks);
        for (turn, speed) in [Turn::Hate, Turn::Death, Turn::GivesUp]
            .iter()
            .flat_map(|&t| [3.0f32, 3.6, 4.5].map(|s| (t, s)))
        {
            let what = format!("{turn:?} at {speed} m/s");
            let start = Instant::now();
            let mut e = chaser(on_plate(-38.0, 0.0), ann, start);
            e.mob.speed = speed;
            e.threat.insert(bob, 5.0);
            let (mut now, mut turned) = (start, None);
            let (mut evading, mut ticks) = (0, 0);
            for tick in 0..400 {
                now += Duration::from_millis(50);
                // Both run down the row of trees, from side to side of it so
                // that they never leave the plate, he a little behind her.
                let along = 0.25 * tick as f32 % 120.0;
                let x = if along < 60.0 {
                    -28.0 + along
                } else {
                    92.0 - along
                };
                let mut targets = vec![(bob, on_plate(x - 0.6, -0.3))];
                if turned.is_none() || turn != Turn::Death {
                    targets.push((ann, on_plate(x, 0.3)));
                }
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                if e.state != EnemyState::Chase {
                    break;
                }
                if e.target == Some(bob) {
                    turned.get_or_insert(now);
                    ticks += 1;
                    evading += usize::from(e.is_evading(now));
                } else if e.stuck.is_some() && turned.is_none() {
                    match turn {
                        Turn::Hate => {
                            e.threat.insert(bob, 100.0);
                        }
                        Turn::Death => turned = Some(now),
                        Turn::GivesUp => {}
                    }
                }
            }
            assert!(turned.is_some(), "{what}: it never turned");
            assert!(ticks > 60, "{what}: after him for {ticks} ticks");
            assert!(
                evading * 10 <= ticks * 3,
                "{what}: evading for {evading} of the {ticks} ticks it was after him"
            );
        }
    }

    /// Somebody on a crate low enough for the mob to strike at them from the
    /// ground is somebody it can get to, whatever it bumped on its way: it is
    /// open as it comes, and it comes. (Standing on anything at all was being
    /// cut off, once it had bumped something: it evaded all the way to them,
    /// and one that was snared gave up before it got there.)
    #[test]
    fn a_crate_it_can_strike_over_is_no_perch() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let ann: EntityId = 1;
        for (top, half) in [(1.0f32, 0.8f32), (1.0, 0.5), (1.4, 0.5)] {
            let mut low = Prism::rect(-half, -half, half, half, 0.0, top);
            low.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            // And a post in its way.
            let t = ground_with(&[low, Prism::rect(19.0, -0.3, 19.6, 0.3, 0.0, 4.0)]);
            let targets = vec![(
                ann,
                Vec3f {
                    x: 0.0,
                    y: top,
                    z: 0.0,
                },
            )];
            for (speed, snared) in [(2.5f32, 0.0f32), (4.0, 0.0), (4.2, 0.5)] {
                let start = Instant::now();
                let mut e = chaser(on_plate(22.0, 0.0), ann, start);
                e.mob.speed = speed;
                let (mut now, mut held, mut evading) = (start, false, 0);
                while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
                    now += Duration::from_millis(50);
                    if snared > 0.0 && !held {
                        e.active_cc.clear();
                        e.apply_cc(ActiveCc::new_snare(snared, 30.0));
                    }
                    let _ = open_tick(&mut e, &targets, &t, now, &mut held);
                    evading += usize::from(e.is_evading(now));
                }
                let what = format!("{top} m crate, {speed} m/s, snared {snared}");
                assert!(held, "{what}: the post held it");
                assert_eq!(e.state, EnemyState::Attack, "{what}: it gets there");
                assert!(evading <= 20, "{what}: evading for {evading} ticks");
            }
        }
    }

    /// A pond or a gully that lies between a mob and its target holds nobody
    /// who never comes to it: whether the ground is in the way is asked of a
    /// mob the ground has stopped. (A mob that had bumped a tree evaded for as
    /// long as the straight line to somebody running round a pond crossed it,
    /// with not a step refused.)
    #[test]
    fn a_pond_it_never_comes_to_does_not_hold_a_mob() {
        use crate::world::obstacles::{Obstacles, Prism};
        let ann: EntityId = 1;
        let mut heights = Vec::with_capacity(61 * 61);
        for iz in 0..=60 {
            for ix in 0..=60 {
                let (x, z) = (ix as f32 - 30.0, iz as f32 - 30.0);
                let off = (9.0 - (x * x + z * z).sqrt()).max(0.0);
                heights.push((10.0 - 1.5 * off).max(4.0));
            }
        }
        let t = crate::world::terrain::Terrain::from_heights(60, 1.0, [0.0; 3], 0.0, heights)
            .unwrap()
            .with_waters(std::sync::Arc::new(
                crate::world::water::Waters::new(vec![crate::world::water::Water {
                    name: "the pond".into(),
                    center: [0.0, 0.0],
                    level: 9.0,
                    radius: 12.0,
                }])
                .unwrap(),
            ))
            .with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(&[Prism::rect(19.0, -0.3, 19.6, 0.3, 0.0, 14.0)]).unwrap(),
            ));
        let bank = |x: f32, z: f32| Vec3f { x, y: 10.0, z };
        let start = Instant::now();
        let mut e = chaser(bank(22.0, 0.0), ann, start);
        let (mut now, mut held, mut evading, mut across) = (start, false, 0, 0);
        for tick in 0..100 {
            now += Duration::from_millis(50);
            let her = bank(-11.0, 1.0 + 0.15 * tick as f32);
            // How near the pond's middle the straight line to her passes.
            let (dx, dz) = (her.x - e.pos.x, her.z - e.pos.z);
            let off = (e.pos.x * dz - e.pos.z * dx).abs() / (dx * dx + dz * dz).sqrt();
            let _ = open_tick(&mut e, &[(ann, her)], &t, now, &mut held);
            across += usize::from(held && off < 7.0);
            evading += usize::from(e.is_evading(now));
            assert!(
                e.pos.xz_distance_to(bank(0.0, 0.0)) > 9.5,
                "it came to the water at {:?}",
                e.pos
            );
        }
        assert!(held, "the post held it");
        assert!(across > 40, "the pond lay between them for {across} ticks");
        assert_eq!(evading, 0, "evading, with nothing in its way");
    }

    /// Nor does it for having been turned off somebody else on the way, as
    /// long as that was somebody it could have got to: the pond he stands
    /// beyond is met when it is met, and holds the mob from then on.
    #[test]
    fn a_pond_is_met_when_it_is_met_after_somebody_in_the_open() {
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let mut heights = Vec::with_capacity(61 * 61);
        for iz in 0..=60 {
            for ix in 0..=60 {
                let (x, z) = (ix as f32 - 30.0, iz as f32 - 30.0);
                let off = (9.0 - (x * x + z * z).sqrt()).max(0.0);
                heights.push((10.0 - 1.5 * off).max(4.0));
            }
        }
        let t = crate::world::terrain::Terrain::from_heights(60, 1.0, [0.0; 3], 0.0, heights)
            .unwrap()
            .with_waters(std::sync::Arc::new(
                crate::world::water::Waters::new(vec![crate::world::water::Water {
                    name: "the pond".into(),
                    center: [0.0, 0.0],
                    level: 9.0,
                    radius: 12.0,
                }])
                .unwrap(),
            ));
        let bank = |x: f32| Vec3f { x, y: 10.0, z: 0.0 };
        let targets = vec![(ann, bank(28.0)), (bob, bank(-14.0))];
        let start = Instant::now();
        let mut e = chaser(bank(16.0), ann, start);
        e.mob.speed = 1.8;
        e.threat.insert(bob, 5.0);
        let (mut now, mut met, mut on_the_way) = (start, 0, 0);
        for tick in 0..200 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            if tick == 10 {
                assert_eq!(e.target, Some(ann));
                e.threat.insert(bob, 100.0);
            } else if tick > 11 {
                assert_eq!(e.target, Some(bob));
                if e.held_by_ground {
                    met += 1;
                } else {
                    on_the_way += 1;
                    assert!(!e.is_evading(now), "evading at {:?}, on its way", e.pos);
                }
                assert!(
                    met <= GRACE_TICKS || e.is_evading(now),
                    "open {met} ticks after the pond stopped it"
                );
            }
        }
        assert!(on_the_way > 60 && met > 40, "{on_the_way}, {met}");
    }

    /// A second of running free gives a mob its second back, also when the
    /// clock had been put aside by then (it had come a metre nearer first).
    #[test]
    fn a_mob_that_has_run_free_has_its_second_back() {
        use crate::world::obstacles::Prism;
        let ann: EntityId = 1;
        // A post in its way at first, and a long wall further on.
        let t = ground_with(&[
            Prism::rect(5.0, -0.3, 5.6, 0.3, 0.0, 3.0),
            Prism::rect(-9.4, -30.0, -9.0, 30.0, 0.0, 3.0),
        ]);
        let start = Instant::now();
        let mut e = chaser(on_plate(8.0, 0.0), ann, start);
        let (mut now, mut held) = (start, false);
        // She stands this side of the wall until it has run a while, then is
        // on the far side of it.
        while e.pos.x > -0.5 {
            now += Duration::from_millis(50);
            let _ = open_tick(&mut e, &[(ann, on_plate(-6.0, 0.0))], &t, now, &mut held);
            assert!(now < start + Duration::from_secs(20));
        }
        assert!(held, "the post held it");
        let beyond = vec![(ann, on_plate(-13.0, 0.0))];
        let (mut open, mut at_the_wall) = (0, None);
        while e.state == EnemyState::Chase && !e.is_evading(now) {
            now += Duration::from_millis(50);
            let _ = open_tick(&mut e, &beyond, &t, now, &mut held);
            if e.stuck.is_some() {
                at_the_wall.get_or_insert(now);
            }
            open += usize::from(at_the_wall.is_some() && !e.is_evading(now));
            assert!(now < start + Duration::from_secs(40), "never held");
        }
        assert!(
            (18..=GRACE_TICKS).contains(&open),
            "its second at the wall was {open} ticks"
        );
    }

    /// And so does having been held by nothing for as long as a mob takes to
    /// give up (`MOB_STUCK_SECS`), when it has glanced off one thing after
    /// another all that time and never had a whole clean second.
    #[test]
    fn what_held_a_mob_long_ago_is_forgotten() {
        let tick = Duration::from_millis(50);
        for (later, used) in [(7.5f32, 1.0f32), (8.5, 0.0)] {
            let start = Instant::now();
            let mut e = chaser(on_plate(8.0, 0.0), 1, start);
            let mut now = start;
            for _ in 0..30 {
                now += tick;
                assert!(!e.stuck_too_long(Stride::Held, Some(1), 9.0, now));
            }
            // A metre and a half nearer, and its clock is put aside.
            now += tick;
            assert!(!e.stuck_too_long(Stride::Glance, Some(1), 7.5, now));
            assert!(e.stuck.is_none() && e.held_carry.is_some());
            let again = now + Duration::from_secs_f32(later);
            while now < again {
                now += tick;
                assert!(!e.stuck_too_long(Stride::Glance, Some(1), 7.0, now));
            }
            now += tick;
            assert!(!e.stuck_too_long(Stride::Held, Some(1), 7.0, now));
            assert_eq!(e.grace_used(now), used, "held again {later} s on");
        }
    }

    /// The top of a deck in the tests below: a bridge's, a pier's, a roof's.
    const DECK: f32 = 3.0;

    /// A deck `half_x` by `half_z` over open ground, its underside over a
    /// walker's head (a bridge, a roof on posts): walked under and stood on.
    fn deck_over(half_x: f32, half_z: f32) -> crate::world::terrain::Terrain {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let mut deck = Prism::rect(-half_x, -half_z, half_x, half_z, DECK - 0.4, DECK);
        deck.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        ground_with(&[deck])
    }

    fn on_deck(x: f32, z: f32) -> Vec3f {
        Vec3f { x, y: DECK, z }
    }

    /// A chase of `ann`, who is moved by `walk` (given the tick's number
    /// since the mob first came under the deck, `None` before) on a deck the
    /// mob can only walk under. How many ticks a blow would have landed in
    /// from the tick the mob came under the deck, and how long after that
    /// tick it gave the chase up (`None` if it never did in two minutes).
    fn chase_under_a_deck(
        t: &crate::world::terrain::Terrain,
        half: (f32, f32),
        speed: f32,
        from: Vec3f,
        mut walk: impl FnMut(Option<usize>) -> Vec3f,
    ) -> (usize, Option<f32>) {
        let ann: EntityId = 1;
        let start = Instant::now();
        let mut e = chaser(from, ann, start);
        e.mob.speed = speed;
        let (mut now, mut open) = (start, 0);
        let mut under_at: Option<(Instant, usize)> = None;
        let mut tick = 0;
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(120) {
            now += Duration::from_millis(50);
            tick += 1;
            let targets = vec![(ann, walk(under_at.map(|(_, at)| tick - at)))];
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, t);
            assert!(
                e.state != EnemyState::Attack,
                "{speed} m/s: it struck a target {DECK} m over its head"
            );
            if under_at.is_none() && e.pos.x.abs() <= half.0 && e.pos.z.abs() <= half.1 {
                under_at = Some((now, tick));
            }
            if under_at.is_some() && e.state == EnemyState::Chase && !e.is_evading(now) {
                open += 1;
            }
        }
        let gave_up = (e.state == EnemyState::Leash)
            .then(|| under_at.map(|(at, _)| now.duration_since(at).as_secs_f32()))
            .flatten();
        (open, gave_up)
    }

    /// A mob under a deck its target stands on (a bridge, a roof it has
    /// walked in under) is below its target as surely as one beside a crate:
    /// no step along the ground brings it within reach. Whatever the target
    /// does up there, the mob has its one second, evades, and goes home in
    /// its time.
    ///
    /// Until 2026-12-22 only a mob standing straight under its target was
    /// held. One whose target paced the deck walked after it underneath with
    /// every step "clear": the clock was put away after a second of those,
    /// and the mob was open to every blow from above for as long as the
    /// target kept walking, never evading for more than a moment and never
    /// going home. A bow or an instant spell from a bridge killed anything at
    /// no risk.
    #[test]
    fn a_target_pacing_a_deck_is_no_progress_for_the_mob_under_it() {
        let limit = crate::world::MOB_STUCK_SECS + 0.5;
        let mut wrong = Vec::new();
        // End to end along a bridge, at a run.
        let half = (12.0f32, 3.0f32);
        let t = deck_over(half.0, half.1);
        for speed in [2.5f32, 4.0, 5.0, 6.5] {
            let (mut x, mut dir) = (-10.0f32, 1.0f32);
            let (open, gave_up) =
                chase_under_a_deck(&t, half, speed, on_plate(20.0, 0.5), |since| {
                    if since.is_some() {
                        x += dir * 0.25;
                        if x.abs() >= 10.0 {
                            dir = -dir;
                        }
                    }
                    on_deck(x, 0.0)
                });
            if open > GRACE_TICKS || gave_up.is_none_or(|secs| secs > limit) {
                wrong.push(format!(
                    "pacing a bridge, mob at {speed} m/s: open {open} ticks, gave up after {gave_up:?} s"
                ));
            }
        }
        // Round and round a wide roof, faster than the mob below can follow:
        // it trails her and is never straight under her.
        let half = (7.0f32, 7.0f32);
        let t = deck_over(half.0, half.1);
        for speed in [2.5f32, 4.0] {
            let (open, gave_up) =
                chase_under_a_deck(&t, half, speed, on_plate(16.0, 0.5), |since| {
                    let turned = since.unwrap_or(0) as f32 * 0.05 * (5.0 / 5.5);
                    on_deck(5.5 * turned.cos(), 5.5 * turned.sin())
                });
            if open > GRACE_TICKS || gave_up.is_none_or(|secs| secs > limit) {
                wrong.push(format!(
                    "circling a roof, mob at {speed} m/s: open {open} ticks, gave up after {gave_up:?} s"
                ));
            }
        }
        // Hopping on the spot: in the air she stands on nothing, and is over
        // the deck all the same.
        let half = (4.0f32, 4.0f32);
        let t = deck_over(half.0, half.1);
        let (open, gave_up) = chase_under_a_deck(&t, half, 2.5, on_plate(12.0, 0.5), |since| {
            // Fourteen ticks a jump, as a player's is (0.7 s).
            let up = since.map_or(0.0, |n| {
                let s = (n % 14) as f32 * 0.05;
                (7.0 * s - 10.0 * s * s).max(0.0)
            });
            Vec3f {
                x: 0.0,
                y: DECK + up,
                z: 0.0,
            }
        });
        if open > GRACE_TICKS || gave_up.is_none_or(|secs| secs > limit) {
            wrong.push(format!(
                "hopping on a deck: open {open} ticks, gave up after {gave_up:?} s"
            ));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The other way up: a mob on a deck whose target is on the ground
    /// underneath is over them wherever it walks up there, and strikes at
    /// nobody through a floor. Whatever they do down there, it has its one
    /// second, evades, and goes home in its time.
    #[test]
    fn a_target_pacing_under_a_deck_is_no_progress_for_the_mob_on_it() {
        let limit = crate::world::MOB_STUCK_SECS + 0.5;
        let mut wrong = Vec::new();
        let half = (12.0f32, 3.0f32);
        let t = deck_over(half.0, half.1);
        for speed in [2.5f32, 4.0, 5.0, 6.5] {
            for (what, reach) in [
                ("end to end", 10.0f32),
                ("a few paces", 2.0),
                ("not at all", 0.0),
            ] {
                let ann: EntityId = 1;
                let start = Instant::now();
                let mut e = chaser(on_deck(6.0, 0.5), ann, start);
                e.mob.speed = speed;
                let (mut x, mut dir) = (-reach.min(1.0), 1.0f32);
                let (mut now, mut open) = (start, 0);
                while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
                    now += Duration::from_millis(50);
                    if reach > 0.0 {
                        x += dir * 0.25;
                        if x.abs() >= reach {
                            dir = -dir;
                        }
                    }
                    let targets = vec![(ann, on_plate(x, 0.0))];
                    let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                    assert!(
                        e.state != EnemyState::Attack || (e.pos.y - DECK).abs() > 0.01,
                        "{speed} m/s: it struck through a deck"
                    );
                    open += usize::from(e.state == EnemyState::Chase && !e.is_evading(now));
                }
                let secs = now.duration_since(start).as_secs_f32();
                if open > GRACE_TICKS || e.state != EnemyState::Leash || secs > limit {
                    wrong.push(format!(
                        "pacing {what} under it, mob at {speed} m/s: open {open} ticks, {:?} at {:?} after {secs:.1} s",
                        e.state, e.pos
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// A mob rooted under a deck, with nothing having stopped a step of its
    /// yet, is held there from the tick its target is up on that deck, as a
    /// walking one is: it has its second, evades, and gives up in its time.
    /// (Only the soak of the fights said so, and that by a fight in which the
    /// mob could have walked up a bank to them; 2026-12-23.)
    #[test]
    fn a_mob_rooted_under_a_deck_is_held_there() {
        let t = deck_over(6.0, 6.0);
        let ann: EntityId = 1;
        let start = Instant::now();
        let mut e = chaser(on_plate(3.0, 0.5), ann, start);
        let (mut now, mut open) = (start, 0);
        // A few steps after her on the ground, a root, and she is up there.
        for _ in 0..3 {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&[(ann, on_plate(-3.0, 0.0))], &[], &[], 0.05, now, &t);
        }
        assert!(e.stuck.is_none(), "nothing has held it yet");
        e.apply_cc(ActiveCc {
            kind: CcKind::Root,
            remaining: 15.0,
        });
        let rooted_at = now;
        let targets = vec![(ann, on_deck(-3.0, 0.0))];
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            open += usize::from(e.state == EnemyState::Chase && !e.is_evading(now));
        }
        assert!(open <= GRACE_TICKS, "open for {open} ticks");
        assert_eq!(e.state, EnemyState::Leash, "it gives up, rooted or not");
        let took = now.duration_since(rooted_at).as_secs_f32();
        assert!(
            took <= crate::world::MOB_STUCK_SECS + 0.2,
            "it gave up {took} s after the root"
        );
    }

    /// A second of running free lets go of a mob, and a second of standing
    /// rooted or stunned between two steps of that is none.
    #[test]
    fn standing_still_is_no_run_at_anybody() {
        let player: EntityId = 1;
        for kind in [CcKind::Root, CcKind::Stun, CcKind::Mez] {
            let t = house_with_a_door();
            let start = Instant::now();
            let mut e = chaser(on_plate(-0.8, 0.0), player, start);
            e.mob.faction = Some("wildlife".into());
            let (inside, outside) = (on_plate(9.0, 0.0), on_plate(-20.0, 0.0));
            let mut now = start;
            let mut tick = |e: &mut Entity, at: Vec3f| {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&[(player, at)], &[], &[], 0.05, now, &t);
                e.grace_used(now)
            };
            // Held at the door for its second and more.
            for _ in 0..30 {
                tick(&mut e, inside);
            }
            assert_eq!(tick(&mut e, inside), crate::world::EVADE_GRACE_SECS);
            // They are out in the open: a step or two at them, two seconds
            // of standing, and a step or two more.
            for _ in 0..3 {
                tick(&mut e, outside);
            }
            e.apply_cc(ActiveCc {
                kind,
                remaining: 60.0,
            });
            for _ in 0..40 {
                tick(&mut e, outside);
            }
            e.active_cc.clear();
            for _ in 0..3 {
                let used = tick(&mut e, outside);
                assert_eq!(used, crate::world::EVADE_GRACE_SECS, "after {kind:?}");
            }
            // And a second of running is one.
            for _ in 0..21 {
                tick(&mut e, outside);
            }
            assert_eq!(tick(&mut e, outside), 0.0, "{kind:?}");
        }
    }

    /// Two on one bridge have one second between them, as two on one rock
    /// have. (Given up on, the first was no goal for one tick before the
    /// clock turned to the second, a tick in which every blow landed and put
    /// the first back on the mob's list: it never went home.)
    #[test]
    fn two_on_one_deck_have_one_second_of_grace_between_them() {
        let t = deck_over(4.0, 4.0);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let targets = vec![(ann, on_deck(-0.8, 0.0)), (bob, on_deck(0.8, 0.3))];
        let start = Instant::now();
        let mut e = chaser(on_plate(10.0, 0.7), ann, start);
        e.threat.insert(bob, 5.0);
        let (mut now, mut held, mut open) = (start, false, 0);
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            if open_tick(&mut e, &targets, &t, now, &mut held) {
                // Both hit it, which puts each back on its list.
                open += 1;
                for who in [ann, bob] {
                    *e.threat.entry(who).or_insert(0.0) += 10.0;
                    *e.aggro.entry(who).or_insert(0.0) += 10.0;
                }
            }
        }
        assert!(held, "it was never held");
        assert!(
            open <= GRACE_TICKS,
            "open to the two of them for {open} ticks"
        );
        assert_eq!(e.state, EnemyState::Leash, "it goes home");
        let took = now.duration_since(start).as_secs_f32();
        assert!(
            took < 2.0 * crate::world::MOB_STUCK_SECS + 6.0,
            "it took {took} s"
        );
    }

    /// A mob outside a house whose roof holds its target evades from the end
    /// of its second to the moment it gives up, every tick, as one beside a
    /// rock does. The spot under its target is free (the house is hollow), so
    /// the rule for a rock did not know it: swinging wide at each corner of
    /// the walls it ran back in with no step refused, was open in those gaps,
    /// and each metre nearer put its clock away, so it never went home.
    #[test]
    fn a_mob_outside_a_house_whose_roof_holds_its_target_evades_without_a_gap() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let player: EntityId = 1;
        let mut wrong = Vec::new();
        for half in [2.5f32, 4.0, 6.0] {
            for speed in [2.5f32, 4.0, 5.0] {
                for (x, z) in [
                    (half + 6.0, 0.0f32),
                    (half + 6.0, 0.7),
                    (half + 4.0, half + 3.0),
                ] {
                    // Four walls with no door, and a roof over them.
                    let (inner, wall) = (half - 0.3, DECK - 0.4);
                    let mut solids = vec![
                        Prism::rect(-half, -half, half, -inner, 0.0, wall),
                        Prism::rect(-half, inner, half, half, 0.0, wall),
                        Prism::rect(-half, -inner, -inner, inner, 0.0, wall),
                        Prism::rect(inner, -inner, half, inner, 0.0, wall),
                    ];
                    let mut roof = Prism::rect(-half, -half, half, half, wall, DECK);
                    roof.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                    solids.push(roof);
                    let t = ground_with(&solids);
                    let start = Instant::now();
                    let mut e = chaser(on_plate(x, z), player, start);
                    e.mob.speed = speed;
                    let targets = vec![(player, on_deck(0.0, 0.0))];
                    let mut now = start;
                    let (mut held_for, mut gaps) = (0, 0);
                    while e.state == EnemyState::Chase && now < start + Duration::from_secs(40) {
                        now += Duration::from_millis(50);
                        let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                        if e.is_evading(now) {
                            held_for += 1;
                        } else if held_for > 0 {
                            gaps += 1;
                        }
                    }
                    let what = format!("{half} m, {speed} m/s, from ({x}, {z})");
                    if e.state != EnemyState::Leash {
                        wrong.push(format!("{what}: it never gave up"));
                    } else if gaps > 0 {
                        wrong.push(format!("{what}: open for {gaps} ticks of its hold"));
                    } else if (held_for as f32) * 0.05
                        < crate::world::MOB_STUCK_SECS - crate::world::EVADE_GRACE_SECS - 0.1
                    {
                        wrong.push(format!("{what}: held only {held_for} ticks"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// What the rule above must not catch: a mob that can get to its target
    /// gets to it and is never held for being under something on the way.
    #[test]
    fn a_deck_on_the_way_holds_nobody_who_can_get_there() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let ann: EntityId = 1;
        let start = Instant::now();
        // Its target stands on the ground beyond a bridge it runs under.
        let t = deck_over(3.0, 12.0);
        let targets = vec![(ann, on_plate(-14.0, 0.0))];
        let mut e = chaser(on_plate(14.0, 0.0), ann, start);
        let mut now = start;
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(e.stuck.is_none(), "held under a bridge at {:?}", e.pos);
        }
        assert_eq!(e.state, EnemyState::Attack, "it runs under and strikes");

        // Its target stands on a deck it is on itself: it walks the deck.
        let t = deck_over(12.0, 3.0);
        let targets = vec![(ann, on_deck(-10.0, 0.0))];
        let mut e = chaser(on_deck(10.0, 0.0), ann, start);
        let mut now = start;
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(e.stuck.is_none(), "held on the deck at {:?}", e.pos);
            assert!((e.pos.y - DECK).abs() < 0.01, "off the deck at {:?}", e.pos);
        }
        assert_eq!(e.state, EnemyState::Attack, "it walks the deck and strikes");

        // Its target is under a deck, and it is on another, higher one: it
        // walks off its own and in after them.
        let deck = |x0: f32, x1: f32, top: f32| {
            let mut deck = Prism::rect(x0, -3.0, x1, 3.0, top - 0.4, top);
            deck.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            deck
        };
        let t = ground_with(&[deck(4.0, 12.0, DECK), deck(-8.0, -2.0, DECK - 0.4)]);
        let targets = vec![(ann, on_plate(-5.0, 0.0))];
        let mut e = chaser(on_deck(10.0, 0.0), ann, start);
        let mut now = start;
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(e.stuck.is_none(), "held on another deck at {:?}", e.pos);
        }
        assert_eq!(e.state, EnemyState::Attack, "it goes in after them");

        // Its target stands on the far bank of deep water with a bridge
        // over it, and a post stood in its way to the bridge: held by the
        // post, it comes round and runs over, held by nothing more. (A bridge
        // is not the water under it.)
        let mut bridge = Prism::rect(-9.0, -2.0, 9.0, 2.0, 9.7, 10.0);
        bridge.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let mut heights = Vec::with_capacity(61 * 61);
        for _ in 0..=60 {
            for ix in 0..=60 {
                let off = (8.0 - (ix as f32 - 30.0).abs()).max(0.0);
                heights.push((10.0 - 1.5 * off).max(4.0));
            }
        }
        let t = crate::world::terrain::Terrain::from_heights(60, 1.0, [0.0; 3], 0.0, heights)
            .unwrap()
            .with_waters(std::sync::Arc::new(
                crate::world::water::Waters::new(vec![crate::world::water::Water {
                    name: "under the bridge".into(),
                    center: [0.0, 0.0],
                    level: 9.0,
                    radius: 60.0,
                }])
                .unwrap(),
            ))
            .with_obstacles(std::sync::Arc::new(
                crate::world::obstacles::Obstacles::from_prisms(&[
                    bridge,
                    Prism::rect(11.0, -0.3, 11.6, 0.3, 0.0, 14.0),
                ])
                .unwrap(),
            ));
        assert!(t.float_height(0.0, 0.0).is_some(), "deep under the bridge");
        let bank = |x: f32| Vec3f { x, y: 10.0, z: 0.0 };
        let targets = vec![(ann, bank(-12.0))];
        let mut e = chaser(bank(14.0), ann, start);
        let (mut now, mut held, mut over) = (start, false, 0);
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            held |= e.stuck.is_some();
            if e.pos.x.abs() < 6.0 {
                over += 1;
                assert!(e.stuck.is_none(), "held on the bridge at {:?}", e.pos);
            }
        }
        assert!(held, "the post held it on its way");
        assert!(over > 40, "it went over the bridge: {over} ticks");
        assert_eq!(e.state, EnemyState::Attack, "it crosses and strikes");

        // Its target stands on a crate up a hill, and a beam hangs over the
        // way to the hill's foot, lower than the crate's top: walking under
        // the beam is on the way there.
        let mut heights = Vec::with_capacity(41 * 41);
        for _ in 0..=40 {
            for ix in 0..=40 {
                heights.push((ix as f32 - 20.0).clamp(0.0, 10.0) * 0.4);
            }
        }
        let mut on_the_hill = Prism::rect(12.0, -1.0, 14.0, 1.0, 3.0, 4.6);
        on_the_hill.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = crate::world::terrain::Terrain::from_heights(40, 1.0, [0.0; 3], 0.0, heights)
            .unwrap()
            .with_obstacles(std::sync::Arc::new(
                crate::world::obstacles::Obstacles::from_prisms(&[
                    on_the_hill,
                    Prism::rect(-8.0, -4.0, -5.0, 4.0, 2.5, 3.0),
                ])
                .unwrap(),
            ));
        let targets = vec![(
            ann,
            Vec3f {
                x: 12.6,
                y: 4.6,
                z: 0.0,
            },
        )];
        let mut e = chaser(on_plate(-14.0, 0.0), ann, start);
        let mut now = start;
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            assert!(
                e.stuck.is_none() || e.pos.x > 5.0,
                "held under the beam at {:?}",
                e.pos
            );
        }
        assert_eq!(
            e.state,
            EnemyState::Attack,
            "it goes up the hill and strikes"
        );

        // Its target stands at the head of a stair of steps a walker takes,
        // and a post stands in its way to the stair's foot: held by the post,
        // it comes round, climbs and strikes. (Held, and its target out of
        // reach over its head on something: it evades until it is within
        // reach of that height, which the stair gives it in good time.)
        let mut solids = vec![Prism::rect(15.4, -0.3, 16.0, 0.3, 0.0, 4.0)];
        for k in 1..=7 {
            let x0 = 12.0 - 1.5 * k as f32;
            let mut step = Prism::rect(x0, -3.0, x0 + 1.5, 3.0, 0.0, 0.45 * k as f32);
            step.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            solids.push(step);
        }
        let head = 0.45 * 7.0;
        // First without the post, all of it in a hall: a roof hangs over the
        // mob the whole way, over the stair's head as well, and holds nobody.
        let mut hall = solids[1..].to_vec();
        hall.push(Prism::rect(-6.0, -6.0, 24.0, 6.0, 8.0, 8.4));
        let t = ground_with(&hall);
        let up_there = Vec3f {
            x: 2.0,
            y: head,
            z: 0.0,
        };
        let mut e = chaser(on_plate(20.0, 0.0), ann, start);
        let mut now = start;
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&[(ann, up_there)], &[], &[], 0.05, now, &t);
            assert!(e.stuck.is_none(), "held in the hall at {:?}", e.pos);
        }
        assert_eq!(
            e.state,
            EnemyState::Attack,
            "it climbs the stair in the hall"
        );

        let t = ground_with(&solids);
        let targets = vec![(
            ann,
            Vec3f {
                x: 2.0,
                y: head,
                z: 0.0,
            },
        )];
        let mut e = chaser(on_plate(20.0, 0.0), ann, start);
        let (mut now, mut held) = (start, false);
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            held |= e.stuck.is_some();
        }
        assert!(held, "the post held it on its way");
        assert_eq!(
            e.state,
            EnemyState::Attack,
            "it climbs the stair and strikes"
        );
    }

    /// A ground of 1 m cells, 60 m across, whose height at each corner is
    /// `height` of how far that corner lies off a tongue of ground: 10 m
    /// wide, from the north edge down to z = 6, with a round end. What
    /// surrounds the tongue (deep water, a cliff, a river and its far bank)
    /// is walked, run or swum round in a U, and a mob on the tongue crosses
    /// it from side to side.
    fn tongue(height: impl Fn(f32) -> f32) -> crate::world::terrain::Terrain {
        let mut heights = Vec::with_capacity(61 * 61);
        for iz in 0..=60 {
            for ix in 0..=60 {
                heights.push(height(off_tongue(ix as f32 - 30.0, iz as f32 - 30.0)));
            }
        }
        crate::world::terrain::Terrain::from_heights(60, 1.0, [0.0; 3], 0.0, heights).unwrap()
    }

    /// How far (x, z) lies off the tongue; 0 on it.
    fn off_tongue(x: f32, z: f32) -> f32 {
        let (dx, dz) = ((x.abs() - 5.0).max(0.0), (z - 6.0).max(0.0));
        (dx * dx + dz * dz).sqrt()
    }

    /// The place `along` metres down the U that lies `off` metres round the
    /// tongue: down its east side, round its end, up its west side, and back.
    fn round_the_tongue(off: f32, along: f32) -> (f32, f32) {
        let side = 14.0f32;
        let (reach, bottom) = (5.0 + off, 6.0 + off);
        let whole = 2.0 * side + 2.0 * reach;
        let mut s = along.rem_euclid(2.0 * whole);
        if s > whole {
            s = 2.0 * whole - s;
        }
        if s < side {
            (reach, bottom - side + s)
        } else if s < side + 2.0 * reach {
            (reach - (s - side), bottom)
        } else {
            (-reach, bottom - (s - side - 2.0 * reach))
        }
    }

    /// Two minutes of a chase from (0, -12) of somebody who goes round the
    /// tongue `off` metres out at `pace`, three seconds on and two standing
    /// (a cast): how many ticks a blow would have landed in after the mob was
    /// first held, and how long after that it gave the chase up, if it did.
    fn chase_round_the_tongue(
        t: &crate::world::terrain::Terrain,
        speed: f32,
        off: f32,
        pace: f32,
        y: impl Fn(f32, f32) -> f32,
    ) -> (usize, Option<f32>) {
        let ann: EntityId = 1;
        let start = Instant::now();
        let from = Vec3f {
            x: 0.0,
            y: t.ground(0.0, -12.0),
            z: -12.0,
        };
        let mut e = chaser(from, ann, start);
        e.mob.speed = speed;
        let (mut now, mut held, mut open, mut along) = (start, false, 0, 0.0f32);
        let mut held_at = None;
        for tick in 0..2_400 {
            now += Duration::from_millis(50);
            if tick % 100 < 60 {
                along += pace * 0.05;
            }
            let (x, z) = round_the_tongue(off, along);
            let targets = vec![(ann, Vec3f { x, y: y(x, z), z })];
            open += usize::from(open_tick(&mut e, &targets, t, now, &mut held));
            assert!(e.state != EnemyState::Attack, "it reached her");
            if held && held_at.is_none() {
                held_at = Some(now);
            }
            if e.state == EnemyState::Leash {
                let since = held_at.expect("it was held before it gave up");
                return (open, Some(now.duration_since(since).as_secs_f32()));
            }
        }
        assert!(held, "it was never held");
        (open, None)
    }

    /// Two shut in behind one wall have one second between them, as two on
    /// one rock have. (Given up on, the first was no goal for one tick before
    /// the clock turned to the second, and nothing about where either stood
    /// said so: they stand on open ground, and only the wall is in the way.)
    #[test]
    fn two_behind_one_wall_have_one_second_of_grace_between_them() {
        use crate::world::obstacles::Prism;
        // A pen six metres square with no gate.
        let t = ground_with(&[
            Prism::rect(-3.0, -3.0, 3.0, -2.7, 0.0, 1.1),
            Prism::rect(-3.0, 2.7, 3.0, 3.0, 0.0, 1.1),
            Prism::rect(-3.0, -2.7, -2.7, 2.7, 0.0, 1.1),
            Prism::rect(2.7, -2.7, 3.0, 2.7, 0.0, 1.1),
        ]);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let targets = vec![(ann, on_plate(-1.0, 0.0)), (bob, on_plate(-1.0, 1.0))];
        let start = Instant::now();
        let mut e = chaser(on_plate(9.0, 0.7), ann, start);
        e.threat.insert(bob, 5.0);
        let (mut now, mut held, mut open) = (start, false, 0);
        while e.state == EnemyState::Chase && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            if open_tick(&mut e, &targets, &t, now, &mut held) {
                open += 1;
                for who in [ann, bob] {
                    *e.threat.entry(who).or_insert(0.0) += 10.0;
                    *e.aggro.entry(who).or_insert(0.0) += 10.0;
                }
            }
        }
        assert!(held, "it was never held");
        assert!(
            open <= GRACE_TICKS,
            "open to the two of them for {open} ticks"
        );
        assert_eq!(e.state, EnemyState::Leash, "it goes home");
    }

    /// Two out of its reach in two places, one shut in behind a wall and one
    /// up on something across the way, drawing it off each other: the way
    /// back to either is no way to them, though its first metres are free and
    /// bring it nearer. (A change of target put the clock aside, and only a
    /// held step began another: the mob was open from each turn until it was
    /// back at the wall, for as long as the two cared to take turns; the
    /// keep-away soak, 2026-12-23.)
    #[test]
    fn a_mob_drawn_to_and_fro_is_held_on_the_way_as_well() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        // A pen six metres square with no gate, and a crate nine metres off.
        let mut crated = Prism::rect(12.0, -2.0, 16.0, 2.0, 0.0, PERCH);
        crated.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = ground_with(&[
            Prism::rect(-3.0, -3.0, 3.0, -2.7, 0.0, 1.1),
            Prism::rect(-3.0, 2.7, 3.0, 3.0, 0.0, 1.1),
            Prism::rect(-3.0, -2.7, -2.7, 2.7, 0.0, 1.1),
            Prism::rect(2.7, -2.7, 3.0, 2.7, 0.0, 1.1),
            crated,
        ]);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let targets = vec![(ann, on_plate(0.5, 0.0)), (bob, up(14.0, 0.0))];
        // However often they take turns.
        for every in [20, 40, 70] {
            let start = Instant::now();
            let mut e = chaser(on_plate(8.0, 0.7), ann, start);
            e.threat.insert(bob, 5.0);
            let (mut now, mut held, mut open, mut turns) = (start, false, 0, 0);
            for tick in 1..=1_200 {
                now += Duration::from_millis(50);
                open += usize::from(open_tick(&mut e, &targets, &t, now, &mut held));
                assert_eq!(e.state, EnemyState::Chase, "drawn off in time each time");
                if held && tick % every == 0 {
                    let (on, other) = if e.target == Some(ann) {
                        (ann, bob)
                    } else {
                        (bob, ann)
                    };
                    let most = e.threat.get(&on).copied().unwrap_or(0.0);
                    e.threat.insert(other, most * 1.5 + 1.0);
                    turns += 1;
                }
            }
            assert!(turns > 10, "only {turns} turns");
            assert!(
                open <= GRACE_TICKS,
                "a turn every {every} ticks: open for {open} ticks over {turns} turns"
            );
        }
    }

    /// Two of them out of its reach in two places hold a mob between them
    /// though it comes to neither: the one it is turned off is no fight for it,
    /// met yet or not. (Nothing was asked about a mob that had bumped nothing:
    /// turned back each time before it got to either of them, by a pair on two
    /// rocks, on two banks or in two pens, it was struck by both for as long
    /// as they cared to; the review of 2026-12-23, as old as the rule.)
    #[test]
    fn a_mob_turned_before_it_gets_to_either_of_two_is_held() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let crate_at = |x: f32| {
            let mut thing = Prism::rect(x - 2.0, -2.0, x + 2.0, 2.0, 0.0, PERCH);
            thing.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            thing
        };
        let pen_at = |x: f32| {
            [
                Prism::rect(x - 3.0, -3.0, x + 3.0, -2.7, 0.0, 1.1),
                Prism::rect(x - 3.0, 2.7, x + 3.0, 3.0, 0.0, 1.1),
                Prism::rect(x - 3.0, -2.7, x - 2.7, 2.7, 0.0, 1.1),
                Prism::rect(x + 2.7, -2.7, x + 3.0, 2.7, 0.0, 1.1),
            ]
        };
        // Sixty metres of level ground with a bed across it on either side.
        let two_beds = |deep: f32| {
            let heights = (0..=60)
                .flat_map(|_| 0..=60i32)
                .map(|ix| {
                    if (11..=16).contains(&(ix - 30).abs()) {
                        deep
                    } else {
                        0.0
                    }
                })
                .collect();
            crate::world::terrain::Terrain::from_heights(60, 1.0, [0.0; 3], -20.0, heights)
                .unwrap()
                .with_obstacles(std::sync::Arc::new(Obstacles::from_prisms(&[]).unwrap()))
        };
        let rivers = two_beds(-3.0).with_waters(std::sync::Arc::new(
            crate::world::water::Waters::new(vec![crate::world::water::Water {
                name: "the rivers".into(),
                center: [0.0, 0.0],
                level: -0.5,
                radius: 60.0,
            }])
            .unwrap(),
        ));
        let [a, b, c, d] = pen_at(-14.0);
        let [f, g, h, i] = pen_at(14.0);
        // A ring of posts with no room between them, a hand's breadth too wide
        // to strike over: it is no wider than a tree is, to a run beside it.
        let ring_at = |x: f32| {
            (0..12).map(move |k| {
                let (sin, cos) = (k as f32 / 12.0 * std::f32::consts::TAU).sin_cos();
                Prism::round(x + 1.35 * cos, 1.35 * sin, 0.25, 8, 0.0, 1.1)
            })
        };
        let rings: Vec<Prism> = ring_at(-14.0).chain(ring_at(14.0)).collect();
        // A path a metre and a half wide, with a rock as wide as itself on it
        // either way, and to both sides of it ground `deep` metres down.
        let path = |deep: f32| {
            let heights = (-60..=60i32)
                .flat_map(|iz| (0..=120).map(move |_| if iz.abs() <= 1 { 0.0 } else { deep }))
                .collect();
            crate::world::terrain::Terrain::from_heights(120, 0.5, [0.0; 3], -20.0, heights)
                .unwrap()
                .with_obstacles(std::sync::Arc::new(
                    Obstacles::from_prisms(&[
                        Prism::rect(-12.0, -0.5, -11.0, 0.5, -13.0, 3.0),
                        Prism::rect(11.0, -0.5, 12.0, 0.5, -13.0, 3.0),
                    ])
                    .unwrap(),
                ))
        };
        let necks = path(-3.0).with_waters(std::sync::Arc::new(
            crate::world::water::Waters::new(vec![crate::world::water::Water {
                name: "the lake".into(),
                center: [0.0, 0.0],
                level: -0.5,
                radius: 60.0,
            }])
            .unwrap(),
        ));
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let mut wrong = Vec::new();
        for (what, t, at_ann, at_bob) in [
            (
                "two crates",
                ground_with(&[crate_at(-14.0), crate_at(14.0)]),
                up(-14.0, 0.0),
                up(14.0, 0.0),
            ),
            (
                "two pens",
                ground_with(&[a, b, c, d, f, g, h, i]),
                on_plate(-14.0, 0.0),
                on_plate(14.0, 0.0),
            ),
            (
                "two rivers",
                rivers,
                on_plate(-19.0, 0.0),
                on_plate(19.0, 0.0),
            ),
            (
                "two gorges",
                two_beds(-12.0),
                on_plate(-19.0, 0.0),
                on_plate(19.0, 0.0),
            ),
            (
                "two round pens",
                ground_with(&rings),
                on_plate(-14.0, 0.0),
                on_plate(14.0, 0.0),
            ),
            (
                "two rocks on a neck of land",
                necks,
                on_plate(-14.0, 0.0),
                on_plate(14.0, 0.0),
            ),
            (
                "two rocks on a ridge",
                path(-12.0),
                on_plate(-14.0, 0.0),
                on_plate(14.0, 0.0),
            ),
        ] {
            let targets = vec![(ann, at_ann), (bob, at_bob)];
            // However often they take turns: the fastest gets half way.
            for (every, speed) in [10usize, 25, 45]
                .iter()
                .flat_map(|&n| [1.8f32, 3.0, 3.6].map(|s| (n, s)))
            {
                let start = Instant::now();
                let mut e = chaser(on_plate(0.0, 0.4), ann, start);
                e.mob.speed = speed;
                e.threat.insert(bob, 5.0);
                let (mut now, mut turns, mut open) = (start, 0, 0);
                for tick in 1..=1_200 {
                    now += Duration::from_millis(50);
                    let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                    assert_eq!(
                        e.state,
                        EnemyState::Chase,
                        "{what}: turned in time each time"
                    );
                    assert!(e.pos.x.abs() < 10.0, "{what}: it got to {:?}", e.pos);
                    open += usize::from(turns > 0 && !e.is_evading(now));
                    if tick % every == 0 {
                        let (on, other) = if e.target == Some(ann) {
                            (ann, bob)
                        } else {
                            (bob, ann)
                        };
                        let most = e.threat.get(&on).copied().unwrap_or(0.0);
                        e.threat.insert(other, most * 1.3);
                        turns += 1;
                    }
                }
                // Left to it, it gives up on the one and on the other, when it
                // has been to both.
                while e.state == EnemyState::Chase && now < start + Duration::from_secs(120) {
                    now += Duration::from_millis(50);
                    let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                    open += usize::from(e.state == EnemyState::Chase && !e.is_evading(now));
                }
                if turns < 20 || open > GRACE_TICKS || e.state != EnemyState::Leash {
                    wrong.push(format!(
                        "{what}, a turn every {every} ticks, {speed} m/s: open {open} ticks over \
                         {turns} turns, then {:?}",
                        e.state
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Ann and Bob, who stand at `at`, draw `e` off each other every `every`
    /// ticks for `ticks` of them: in how many ticks from the first turn on a
    /// blow would have landed, and in how many of all of them it evaded.
    fn taking_turns(
        e: &mut Entity,
        at: [Vec3f; 2],
        t: &crate::world::terrain::Terrain,
        now: &mut Instant,
        every: usize,
        ticks: usize,
    ) -> (usize, usize) {
        let targets = vec![(1, at[0]), (2, at[1])];
        let (mut turned, mut open, mut evading) = (false, 0, 0);
        for tick in 1..=ticks {
            *now += Duration::from_millis(50);
            let _ = e.tick_ai(&targets, &[], &[], 0.05, *now, t);
            evading += usize::from(e.is_evading(*now));
            open += usize::from(turned && !e.is_evading(*now));
            if tick % every == 0 {
                let on = e.target.unwrap_or(1);
                let most = e.threat.get(&on).copied().unwrap_or(1.0);
                e.threat.insert(if on == 1 { 2 } else { 1 }, most * 1.3);
                turned = true;
            }
        }
        (open, evading)
    }

    /// Two behind one long wall, far apart along it, have one second between
    /// them: a wall met at a shallow angle is a wall. (Looked at three metres
    /// at a time, every stretch of it had a free run beside it, the one on
    /// this side of the wall and the next on that: the two drew the mob to and
    /// fro along it, sliding, in the open; the review of 2026-12-23.) And so
    /// have two behind a covered way that is too low for the mob.
    #[test]
    fn two_along_a_long_wall_have_one_second_between_them() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        // A yard sixty metres long, shut all round, its near side a wall that
        // can be seen over; or open, under a roof the ground rises to.
        let shut_in = |deep: f32, near: Prism| {
            [
                near,
                Prism::rect(-30.0, -deep, 30.0, 0.2 - deep, 0.0, 3.0),
                Prism::rect(-30.0, 0.2 - deep, -29.8, -0.2, 0.0, 3.0),
                Prism::rect(29.8, 0.2 - deep, 30.0, -0.2, 0.0, 3.0),
            ]
        };
        let wall = ground_with(&shut_in(6.0, Prism::rect(-30.0, -0.2, 30.0, 0.0, 0.0, 1.1)));
        let mut roof = Prism::rect(-30.0, -2.0, 30.0, 0.0, 2.15, 2.5);
        roof.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let rising = (-40..=40i32)
            .flat_map(|iz| (0..=80).map(move |_| 0.2 * (-iz).max(0) as f32))
            .collect();
        let covered = crate::world::terrain::Terrain::from_heights(80, 1.0, [0.0; 3], 0.0, rising)
            .unwrap()
            .with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(&shut_in(8.0, roof)).unwrap(),
            ));
        let mut wrong = Vec::new();
        for (what, t, deep) in [
            ("a wall", &wall, 1.6f32),
            ("a wall", &wall, 3.0),
            ("a low roof", &covered, 3.0),
            ("a low roof", &covered, 5.0),
        ] {
            for (every, speed) in [15usize, 45, 80]
                .iter()
                .flat_map(|&n| [1.8f32, 3.0, 4.5].map(|s| (n, s)))
            {
                let at = [-24.0f32, 24.0].map(|x| t.ground_vec(on_plate(x, -deep)));
                let start = Instant::now();
                let mut e = chaser(on_plate(0.0, 0.5), 1, start);
                e.mob.speed = speed;
                e.threat.insert(2, 5.0);
                let mut now = start;
                let (open, _) = taking_turns(&mut e, at, t, &mut now, every, 1_200);
                if open > GRACE_TICKS {
                    wrong.push(format!(
                        "{deep} m behind {what}, a turn every {every} ticks, {speed} m/s: open \
                         {open} ticks"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// How a mob's own walk to somebody ends, each beside what a mob does that
    /// is sent there. A trunk is nothing, unless the ground leaves no room to
    /// go round it, or stops the walk further on; the ground by itself is
    /// told apart, and is asked about elsewhere (`cut_off_from`); and what a
    /// mob stands under or before without looking for a way round stops it,
    /// though there may be a way.
    #[test]
    fn a_wall_is_what_a_mob_finds_no_way_round() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        use crate::world::terrain::Terrain;
        type Ground<'a> = &'a dyn Fn(f32, f32) -> f32;
        let lay = |ground: Ground, prisms: &[Prism]| {
            let vertex = |i: i32| i as f32 * 0.5;
            let heights = (-40..=40)
                .flat_map(|iz| (-40..=40).map(move |ix| (ix, iz)))
                .map(|(ix, iz)| ground(vertex(ix), vertex(iz)))
                .collect();
            Terrain::from_heights(80, 0.5, [0.0; 3], -20.0, heights)
                .unwrap()
                .with_waters(std::sync::Arc::new(
                    crate::world::water::Waters::new(vec![crate::world::water::Water {
                        name: "the water".into(),
                        center: [0.0, 0.0],
                        level: 9.0,
                        radius: 30.0,
                    }])
                    .unwrap(),
                ))
                .with_obstacles(std::sync::Arc::new(Obstacles::from_prisms(prisms).unwrap()))
        };
        let floor = |x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32| {
            let mut p = Prism::rect(x0, z0, x1, z1, base, top);
            p.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            p
        };
        // A trunk on the way, and what is to either side of it there.
        let trunk = Prism::round(0.0, 0.0, 0.35, 6, 0.0, 16.0);
        let beside = |x: f32, z: f32, by: f32, over: f32| {
            10.0 + if z.abs() < 0.25 {
                0.0
            } else {
                by * (1.0 - x.abs() / over).max(0.0)
            }
        };
        let level = |_: f32, _: f32| 10.0;
        let pools = |x: f32, z: f32| beside(x, z, -2.6, 2.0);
        let mounds = |x: f32, z: f32| beside(x, z, 3.0, 1.0);
        let trench = |x: f32, _: f32| 10.0 - 4.0 * (1.5 - x.abs() / 2.0).clamp(0.0, 1.0);
        let cliff = |x: f32, _: f32| if x > 0.0 { 20.0 } else { 10.0 };
        let hillside = |x: f32, _: f32| 10.0 + 0.3 * (x + 8.0);
        // Something low enough to step onto on each side of the trunk, so that
        // it is not bare ground.
        let with_kerbs = |at: f32, top: f32| {
            vec![
                trunk.clone(),
                floor(at, 0.6, at + 0.2, 1.5, 7.0, top),
                floor(at, -1.5, at + 0.2, -0.6, 7.0, top),
            ]
        };
        let before = Prism::round(-5.0, 0.0, 0.35, 6, 0.0, 16.0);
        // The end of a low ledge, and close by it a slanted stone: no more
        // than a step up from the ledge and too high from the ground, so it
        // puts whoever steps down there back up, and a little aside.
        let mut stone = Prism::rect(0.0, 0.0, 1.0, 1.0, 7.0, 10.7);
        stone.corners = vec![
            P2::new(0.25, -0.1),
            P2::new(-0.25, -0.966),
            P2::new(0.27, -1.266),
            P2::new(0.77, -0.4),
        ];
        stone.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        // And two that only its own short steps are held by: a stone down a
        // slope, a step up from a hand before it and more than one from nearer
        // by; and a slab over a slope, whose edge its head only just goes
        // under.
        let down = |x: f32, _: f32| 10.0 - 0.3 * (x + 8.0);
        use Walk::{ByGround, BySolids, There};
        let grounds: [(&str, Ground, Vec<Prism>, Walk); 14] = [
            ("nothing", &level, vec![], There),
            ("a trunk", &level, vec![trunk.clone()], There),
            ("between pools", &pools, vec![trunk.clone()], BySolids),
            ("and kerbs", &pools, with_kerbs(-0.6, 8.4), BySolids),
            ("between mounds", &mounds, vec![trunk.clone()], BySolids),
            ("and kerbs", &mounds, with_kerbs(-1.4, 10.3), BySolids),
            ("water across it", &trench, vec![], ByGround),
            ("a trunk before it", &trench, vec![before], BySolids),
            ("a cliff across it", &cliff, vec![], ByGround),
            // A wall it gets round with a moment of its patience to spare,
            // running free at them for a second.
            (
                "a long wall",
                &level,
                vec![Prism::rect(-0.3, -8.3, 0.3, 8.3, 0.0, 16.0)],
                There,
            ),
            (
                "a stone past a ledge",
                &level,
                vec![floor(-12.0, -3.0, 0.0, 3.0, 7.0, 10.4), stone],
                BySolids,
            ),
            (
                "a stone down a slope",
                &down,
                vec![floor(-0.05, -0.5, 1.0, 0.5, 0.0, 8.16)],
                ByGround,
            ),
            (
                "the edge of a slab",
                &hillside,
                vec![floor(-3.0, -0.5, 0.0, 0.5, 14.48, 14.7)],
                BySolids,
            ),
            (
                "a slab over a rise",
                &hillside,
                vec![floor(-3.0, -0.5, 3.0, 0.5, 13.7, 14.0)],
                BySolids,
            ),
        ];
        for (what, ground, prisms, ends) in grounds {
            let t = lay(ground, &prisms);
            let on = |x: f32| t.ground_vec(on_plate(x, 0.0));
            let (from, her) = (on(-8.0), on(8.0));
            let start = Instant::now();
            let mut e = chaser(from, 1, start);
            // (The zone's slowest, whose steps are the shortest there are.)
            e.mob.speed = 1.8;
            assert_eq!(
                e.own_walk(&t, her, e.feet_in_its_head(her), None),
                ends,
                "{what}"
            );
            let mut now = start;
            while e.state == EnemyState::Chase && now < start + Duration::from_secs(30) {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&[(1, her)], &[], &[], 0.05, now, &t);
            }
            assert_eq!(
                e.state == EnemyState::Attack,
                ends == There,
                "{what}: {:?} at {:?}",
                e.state,
                e.pos
            );
        }
    }

    /// In its head a mob has the patience of one that has used its second,
    /// which is what a mob that asks has done: round a wall a little too long
    /// for that it does not get, though the line from the wall's end on is
    /// bare. (A fresh mob has a second more, and gets round it.)
    #[test]
    fn in_its_head_a_mob_has_the_patience_it_has_left() {
        use crate::world::obstacles::{Obstacles, Prism};
        let behind = |half: f32| {
            let wall = Prism::rect(-0.3, -half, 0.3, half, 0.0, 16.0);
            let t = crate::world::terrain::Terrain::flat(80, 0.5, 10.0).with_obstacles(
                std::sync::Arc::new(Obstacles::from_prisms(&[wall]).unwrap()),
            );
            let on = |x: f32| t.ground_vec(on_plate(x, 0.0));
            let mut e = chaser(on(-8.0), 1, Instant::now());
            e.mob.speed = 1.8;
            e.own_walk(&t, on(8.0), e.feet_in_its_head(on(8.0)), None)
        };
        assert_eq!(behind(8.3), Walk::There);
        assert_eq!(behind(9.4), Walk::BySolids);
    }

    /// The other half of it: between two people it can walk to, with nothing
    /// in its way, a mob is open however they draw it to and fro, whatever
    /// they all stand on and wherever that is. (The way past its next three
    /// metres was looked at from the bare ground, so a quay, a terrace's edge
    /// or a bridge was a wall to a mob standing on it; and how near it has to
    /// come was reckoned from the height it was at, so somebody on a crate up
    /// a hill was out of its reach from the foot of the hill; the review of
    /// 2026-12-23.)
    #[test]
    fn a_mob_drawn_between_two_it_can_walk_to_is_open() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        use crate::world::terrain::Terrain;
        let floor = |x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32| {
            let mut p = Prism::rect(x0, z0, x1, z1, base, top);
            p.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            p
        };
        // Eighty metres by eighty, as high at `x` as `height` says.
        let ground = |height: &dyn Fn(f32) -> f32, prisms: &[Prism]| {
            let heights = (0..=80)
                .flat_map(|_| 0..=80)
                .map(|ix| height(ix as f32 - 40.0))
                .collect();
            Terrain::from_heights(80, 1.0, [0.0; 3], -20.0, heights)
                .unwrap()
                .with_obstacles(std::sync::Arc::new(Obstacles::from_prisms(prisms).unwrap()))
        };
        let spot = |x: f32, y: f32, z: f32| Vec3f { x, y, z };
        // The bed of a river eighteen metres wide between two banks.
        let bed = |x: f32| (10.0 - 1.5 * (8.0 - x.abs()).max(0.0)).max(4.0);
        let hill = |x: f32| 0.2 * (x + 40.0);
        // Trunks to be gone round, with neither side of the way free past the
        // next two.
        let wood: Vec<Prism> = [(5.0, 0.0), (8.0, 1.3), (8.0, -1.3), (11.0, 0.0)]
            .iter()
            .flat_map(|&(x, z)| [x, -x].map(|x| Prism::round(x, z, 0.35, 6, 0.0, 6.0)))
            .collect();
        let mut wrong = Vec::new();
        for (what, t, from, at) in [
            (
                "on a quay",
                ground(&|_| -1.4, &[floor(-30.0, -5.0, 30.0, 5.0, -4.5, 2.5)]),
                spot(0.0, 2.5, 0.0),
                [spot(-20.0, 2.5, 0.0), spot(20.0, 2.5, 1.0)],
            ),
            (
                "over a bridge",
                ground(&bed, &[floor(-9.0, -2.0, 9.0, 2.0, 9.7, 10.0)]),
                spot(0.0, 10.0, 0.0),
                [spot(-20.0, 10.0, 0.0), spot(20.0, 10.0, 0.0)],
            ),
            (
                "to the far bank of a bridge",
                ground(&bed, &[floor(-9.0, -2.0, 9.0, 2.0, 9.7, 10.0)]),
                spot(16.0, 10.0, 0.0),
                [spot(-16.0, 10.0, 0.6), spot(-16.0, 10.0, -0.6)],
            ),
            (
                "crates up a hill",
                ground(
                    &hill,
                    &[
                        floor(9.5, -4.5, 10.5, -3.5, 5.0, hill(10.0) + 1.0),
                        floor(9.5, 3.5, 10.5, 4.5, 5.0, hill(10.0) + 1.0),
                    ],
                ),
                spot(-14.0, hill(-14.0), 0.0),
                [
                    spot(10.0, hill(10.0) + 1.0, -4.0),
                    spot(10.0, hill(10.0) + 1.0, 4.0),
                ],
            ),
            (
                "crates down a hill",
                ground(
                    &hill,
                    &[
                        floor(-10.5, -4.5, -9.5, -3.5, 2.0, hill(-10.0) + 1.0),
                        floor(-10.5, 3.5, -9.5, 4.5, 2.0, hill(-10.0) + 1.0),
                    ],
                ),
                spot(14.0, hill(14.0), 0.0),
                [
                    spot(-10.0, hill(-10.0) + 1.0, -4.0),
                    spot(-10.0, hill(-10.0) + 1.0, 4.0),
                ],
            ),
            (
                "off a rock it stands on",
                ground(&|_| 0.0, &[floor(-3.0, -3.0, 3.0, 3.0, -1.0, 1.5)]),
                spot(0.0, 1.5, 0.0),
                [spot(18.0, 0.0, -7.0), spot(18.0, 0.0, 7.0)],
            ),
            (
                "through a wood",
                ground(&|_| 0.0, &wood),
                spot(0.0, 0.0, 0.0),
                [spot(-20.0, 0.0, 0.1), spot(20.0, 0.0, 0.1)],
            ),
        ] {
            for (every, speed) in [10usize, 25, 45]
                .iter()
                .flat_map(|&n| [1.8f32, 3.0, 4.5].map(|s| (n, s)))
            {
                let start = Instant::now();
                let mut e = chaser(from, 1, start);
                e.mob.speed = speed;
                e.threat.insert(2, 5.0);
                let mut now = start;
                let (_, evading) = taking_turns(&mut e, at, &t, &mut now, every, 300);
                // Left to it, it gets to one of them.
                let (_, still) = taking_turns(&mut e, at, &t, &mut now, usize::MAX, 600);
                // (Bumping a tree is being held for a moment.)
                let most = if what.contains("wood") { 90 } else { 0 };
                if evading + still > most || e.state != EnemyState::Attack {
                    wrong.push(format!(
                        "{what}, a turn every {every} ticks, {speed} m/s: it evaded for {} ticks \
                         and is {:?} at {:?}",
                        evading + still,
                        e.state,
                        e.pos
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Whoever it was after is gone (they feigned death, were ported, died,
    /// left): it is turned off them where they stood, as by hate. On top of a
    /// rock that is no nearer to a fight for whoever it turns on; on open
    /// ground it is nothing. (A mob that had met nothing yet was open all the
    /// way back to the other rock, one feigned death at a time; the review of
    /// 2026-12-23.)
    #[test]
    fn a_target_gone_is_judged_by_where_it_stood() {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let crate_at = |x: f32| {
            let mut thing = Prism::rect(x - 2.0, -2.0, x + 2.0, 2.0, 0.0, PERCH);
            thing.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            thing
        };
        let t = ground_with(&[crate_at(-14.0), crate_at(14.0)]);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        for (at_ann, held) in [(up(-14.0, 0.0), true), (on_plate(-9.0, 0.0), false)] {
            let start = Instant::now();
            let mut e = chaser(on_plate(0.0, 0.4), ann, start);
            e.threat.insert(bob, 5.0);
            let mut now = start;
            let mut targets = vec![(ann, at_ann), (bob, up(14.0, 0.0))];
            for _ in 0..30 {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
            }
            assert!(e.stuck.is_none(), "it has met nothing, at {:?}", e.pos);
            // As a feigned death leaves it (`kills::wipe_hate`).
            targets.remove(0);
            e.threat.remove(&ann);
            e.target = None;
            let mut open = 0;
            for _ in 0..80 {
                now += Duration::from_millis(50);
                let _ = e.tick_ai(&targets, &[], &[], 0.05, now, &t);
                assert_eq!(e.target, Some(bob));
                assert!(e.pos.x < 11.0, "not at his rock yet: {:?}", e.pos);
                open += usize::from(!e.is_evading(now));
            }
            assert_eq!(
                open <= GRACE_TICKS,
                held,
                "she stood at {at_ann:?}: open for {open} ticks of 80 on the way to him"
            );
            assert!(held || open == 80, "nothing held it: open {open} of 80");
        }
    }

    /// Drawn off one it cannot reach by one it can, a mob is open again within
    /// half a second, and free of its clock as it gets there.
    #[test]
    fn a_mob_drawn_off_a_crate_to_somebody_on_the_ground_is_open_again() {
        let t = top_of(2.0);
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let targets = vec![(ann, up(0.0, 0.0)), (bob, on_plate(18.0, 0.0))];
        let start = Instant::now();
        let mut e = chaser(on_plate(8.0, 0.7), ann, start);
        let (mut now, mut held) = (start, false);
        while !e.is_evading(now) {
            now += Duration::from_millis(50);
            let _ = open_tick(&mut e, &targets, &t, now, &mut held);
            assert!(now < start + Duration::from_secs(8), "never held");
        }
        e.threat.insert(bob, 1_000.0);
        let turned = now;
        while e.state == EnemyState::Chase {
            now += Duration::from_millis(50);
            let open = open_tick(&mut e, &targets, &t, now, &mut held);
            assert_eq!(e.target, Some(bob));
            let there = e.state == EnemyState::Attack;
            assert!(
                open || there || now <= turned + Duration::from_millis(600),
                "still evading {:?} after the turn, at {:?}",
                now - turned,
                e.pos
            );
        }
        assert_eq!(e.state, EnemyState::Attack, "it reaches him");
    }

    /// Two of them in two places it cannot get to have one second of grace
    /// between them as well, one on a crate and one over the river. The way
    /// from the crate to the river's edge is no run at anybody: it is held all
    /// along it from the tick it gives up on the one and turns to the other.
    /// (Open all that way, it was struck by both, who were both on its list
    /// again for it, and it went to and fro between them for good.)
    #[test]
    fn a_mob_that_gives_up_on_one_is_held_on_the_way_to_the_next() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        // Sixty metres of level ground with a river across it, thirteen metres
        // off, and a crate in the middle.
        let heights = (0..=60)
            .flat_map(|iz: i32| {
                let bed = (13..=21).contains(&(iz - 30));
                (0..=60).map(move |_| if bed { -4.0 } else { 0.0 })
            })
            .collect();
        let mut thing = Prism::rect(-1.0, -1.0, 1.0, 1.0, 0.0, PERCH);
        thing.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = crate::world::terrain::Terrain::from_heights(60, 1.0, [0.0; 3], -10.0, heights)
            .unwrap()
            .with_waters(std::sync::Arc::new(
                crate::world::water::Waters::new(vec![crate::world::water::Water {
                    name: "the river".into(),
                    center: [0.0, 0.0],
                    level: -0.5,
                    radius: 60.0,
                }])
                .unwrap(),
            ))
            .with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(&[thing]).unwrap(),
            ));
        let (ann, bob): (EntityId, EntityId) = (1, 2);
        let targets = vec![(ann, up(0.0, 0.0)), (bob, on_plate(0.0, 23.5))];
        for (first, second) in [(ann, bob), (bob, ann)] {
            let start = Instant::now();
            let mut e = chaser(on_plate(0.7, 6.0), first, start);
            e.threat.insert(second, 5.0);
            let (mut now, mut held, mut open) = (start, false, 0);
            let mut after = std::collections::HashSet::new();
            while e.state == EnemyState::Chase && now < start + Duration::from_secs(120) {
                now += Duration::from_millis(50);
                if open_tick(&mut e, &targets, &t, now, &mut held) {
                    open += 1;
                    for who in [ann, bob] {
                        *e.threat.entry(who).or_insert(0.0) += 10.0;
                        *e.aggro.entry(who).or_insert(0.0) += 10.0;
                    }
                }
                after.extend(e.target);
            }
            assert_eq!(after.len(), 2, "it was after both of them");
            assert!(open <= GRACE_TICKS, "from {first}: open for {open} ticks");
            assert_eq!(e.state, EnemyState::Leash, "from {first}: it goes home");
        }
    }

    /// Only a mob on the hunt is asked whether a straight walk would get it
    /// there. A pet that has bumped something swims after its owner over deep
    /// water (it was no worse off for the bump, and is not fetched to them in
    /// one jump eight seconds on), and a mob on its way home that has bumped
    /// something walks to the foot of the cliff its home is up before it is
    /// brought there.
    #[test]
    fn a_pet_and_a_mob_going_home_are_not_asked_about_the_ground() {
        let bumped = |start: Instant, goal: Option<EntityId>, far: f32| {
            Some(StuckClock {
                since: start,
                goal,
                start_dist: far,
                last_refused: start,
            })
        };
        let start = Instant::now();

        let owner: EntityId = 7;
        let t = tongue(|off| (10.0 - 1.5 * off).max(4.0)).with_waters(std::sync::Arc::new(
            crate::world::water::Waters::new(vec![crate::world::water::Water {
                name: "round the tongue".into(),
                center: [0.0, 0.0],
                level: 9.0,
                radius: 60.0,
            }])
            .unwrap(),
        ));
        let afloat = |z: f32| Vec3f { x: 14.0, y: 7.7, z };
        let mut pet = Entity::from_pet_summon(owner, afloat(-29.0), template(), start);
        pet.stuck = bumped(start, Some(owner), 4.0);
        let mut now = start;
        for tick in 0..240 {
            now += Duration::from_millis(50);
            // As fast as the pet swims, so it never catches up.
            let swum = tick as f32 * 0.05 * pet.mob.speed;
            let before = pet.pos;
            let _ = pet.tick_ai(&[(owner, afloat(-24.5 + swum))], &[], &[], 0.05, now, &t);
            assert!(
                pet.pos.distance_to(before) < 0.5,
                "fetched from {before:?} to {:?}, tick {tick}",
                pet.pos
            );
        }

        let t = tongue(|off| if off > 0.0 { 12.0 } else { 0.0 });
        let home = Vec3f {
            x: 0.0,
            y: 12.0,
            z: 10.0,
        };
        let mut e = Entity::from_spawn(0, home, template(), start);
        e.pos = on_plate(0.0, -20.0);
        e.transition(EnemyState::Leash, start);
        e.stuck = bumped(start, None, 30.0);
        e.held_by_ground = true;
        let mut now = start;
        let mut last = e.pos;
        while e.state == EnemyState::Leash && now < start + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            if e.pos.y < 1.0 {
                last = e.pos;
            }
            let _ = e.tick_ai(&[], &[], &[], 0.05, now, &t);
        }
        assert_eq!(e.state, EnemyState::Idle, "it got home");
        assert!(
            last.z > 5.0,
            "brought home from {last:?}, not from the foot of the cliff"
        );
    }

    /// What `chase_round_the_tongue` may come to: the one second, and home in
    /// the clock's time.
    fn over_its_second(what: &str, runs: &[(f32, (usize, Option<f32>))]) -> Vec<String> {
        runs.iter()
            .filter(|(_, (open, gave_up))| {
                *open > GRACE_TICKS
                    || gave_up.is_none_or(|secs| secs > crate::world::MOB_STUCK_SECS + 0.5)
            })
            .map(|(speed, (open, gave_up))| {
                format!(
                    "{what}, mob at {speed} m/s: open {open} ticks, gave up after {gave_up:?} s"
                )
            })
            .collect()
    }

    /// A target the ground or the water keeps a mob from is worth one second,
    /// as one on a rock is, however it moves. A mob is a straight walker: it
    /// is held at a shore or at a cliff's foot, and somebody going round a
    /// point of land, a gorge's rim or a river's bend gives it free steps
    /// across its own side every time they pass its end. Those steps were a
    /// clean run (nothing but solids was looked for between it and them), so
    /// each crossing put its clock away and each shore gave it a new second:
    /// time for a cast at every stop, at no risk, for as long as they liked
    /// (2026-12-22; as old as the clean second, 2026-11-17).
    #[test]
    fn a_target_beyond_water_or_a_cliff_is_no_clean_run() {
        const SPEEDS: [f32; 4] = [1.8, 2.4, 3.6, 4.5];
        let lake = || {
            std::sync::Arc::new(
                crate::world::water::Waters::new(vec![crate::world::water::Water {
                    name: "round the tongue".into(),
                    center: [0.0, 0.0],
                    level: 9.0,
                    radius: 60.0,
                }])
                .unwrap(),
            )
        };
        let mut wrong = Vec::new();

        // Swimming round a point of land. (Swimming depth begins 1.5 m off
        // it; she is four metres off, at a good swimmer's pace.)
        let t = tongue(|off| (10.0 - 1.5 * off).max(4.0)).with_waters(lake());
        let runs: Vec<_> = SPEEDS
            .iter()
            .map(|&v| (v, chase_round_the_tongue(&t, v, 4.0, 3.0, |_, _| 7.7)))
            .collect();
        wrong.extend(over_its_second("swimming round a point", &runs));

        // Walking a gorge's rim, twelve metres over its floor.
        let t = tongue(|off| if off > 0.0 { 12.0 } else { 0.0 });
        let runs: Vec<_> = SPEEDS
            .iter()
            .map(|&v| {
                (
                    v,
                    chase_round_the_tongue(&t, v, 2.5, 5.0, |x, z| t.ground(x, z)),
                )
            })
            .collect();
        wrong.extend(over_its_second("walking a gorge's rim", &runs));

        // Walking the outer bank of a river's bend, fourteen metres off.
        let t = tongue(|off| {
            let near = 10.0 - 1.5 * off;
            let far = 10.0 - 1.5 * (13.0 - off);
            near.max(far).clamp(4.0, 10.0)
        })
        .with_waters(lake());
        let runs: Vec<_> = SPEEDS
            .iter()
            .map(|&v| {
                (
                    v,
                    chase_round_the_tongue(&t, v, 14.0, 5.0, |x, z| t.ground(x, z)),
                )
            })
            .collect();
        wrong.extend(over_its_second("walking a river's far bank", &runs));

        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
