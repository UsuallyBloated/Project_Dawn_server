//! The ring soak: several mobs set on one player or on two, each ticked
//! through its real AI step and then all of them through the making of room
//! (`entity::spread::make_room_all`), as the tick's AI step plays them. The
//! mob soak (`super::mobs`) holds one mob's chase; nothing in it ever has a
//! second mob, so it says nothing of mobs that come to rest in one another and
//! step aside. A ring is built from bytes on the same grounds (shelves, hills,
//! cliffs, columns, crates, bridges, water, a tall perch or two, usually a
//! wall with a door): two to ten mobs start from one spot or from several,
//! each after one of the players; a player stands on the ground or on a top,
//! steps a pace aside (and sometimes a second time, while the mobs are on
//! their way: a pace, or a shuffle of a hand or two), goes somewhere else
//! or hops on the spot now and then, and in one ring in five steps back from
//! a mob that is on its walk, to just past what a jump allows, and hops (what
//! somebody would do to pull a mob about); and now
//! and then a mob is rooted, stunned, mezzed or snared, or turns on the other
//! player. One ring in six is fought at a door: the wall stands a pace or
//! three before the player, so the mobs come within reach on their way
//! through it. Every tick:
//!
//! * every mob is where a mob may be (`mobs::where_a_mob_may_be`), swings
//!   only within its reach, is never walled in a doorway, and its chase of
//!   somebody who stands still ends within the mob soak's bound
//!   (`mobs::chase_bound`);
//! * the making of room moves only a mob that is striking (in its attack,
//!   its target within the reach it strikes from), is not held, is not
//!   lined up on a doorway ahead of it and was on its way to a place; it
//!   leaves every mob within the reach it strikes from that was, and no
//!   further from its target than its reach, or than
//!   it was; no step of it is longer than a walk's (half its pace, a snare
//!   counted, 2.5 m a second at the most), changes the footing by more than
//!   `LEVEL_MOST_M`, leaves the plate or goes into a doorway; and every step
//!   is one the mob's own feet take, and take back (`entity::feet_step`): it
//!   is never walked where it could not walk back from, so the making of
//!   room puts no mob on a perch and keeps none at somebody it cannot get
//!   to;
//! * where somebody stands is the floor under them, the soak's own book of
//!   it, and every rule about a place, a reach or a walk cut short is asked
//!   of that;
//! * every step of it leaves a mob where it goes on striking through a jump
//!   of its target's (they within the reach it strikes from, less a hair, on
//!   their feet and at the top of a jump), or, for one that did not where it
//!   stood, with the top of that jump no further from it; so a hop on the
//!   spot breaks off the attack of no mob on its walk that struck on through
//!   a jump where it set off, while nothing else has changed;
//! * a mob sets off only because somebody who was at its target before it
//!   (the soak keeps its own book of who has struck at whom, and since when)
//!   stands, or is going, where it stands; for a place that is nobody's who
//!   was there before it, within its reach, and on one of the rings it
//!   weighs (`Entity::rings`); and when it gets there and nothing has
//!   changed on the way, it sees its target, its feet walk straight at them
//!   (never the far side of a wall's end), and they are within the reach it
//!   strikes from on their feet and at the top of a jump;
//! * so a mob that has made its room strikes on from it for as long as its
//!   target stands on that spot, jump as they may: it is never out of its
//!   attack, and never moved, until they step away, it turns on another, or
//!   it sets off for room again;
//! * a walk is cut short only by something that has changed since the mob
//!   set off (its target moved, a door, a snare, a hold, its attack broken
//!   off): one whose step is `HEAD_STEP_M` or more took that very walk in
//!   its head first; and a mob's own turn ends a walk only by breaking off
//!   its attack;
//! * no tick asks more than a tick may: its looks of the walking rule
//!   (`TICK_ASKS_MOST`), any one look (`LOOK_ASKS_MOST`), and no more look
//!   than `TICK_LOOKS_MOST`;
//! * it changes nothing of what judges whether a mob can get to its target:
//!   the stuck clock, what it used of its second, what held it, its way along
//!   a wall, its doors, its target, its hate, its last swing;
//! * every crossing of an AOI cell's edge it makes is told, and nothing else;
//! * a ring whose mobs, players and doors have not changed for
//!   `SETTLED_TICKS` has made its room: nobody steps aside after that, and
//!   `OPEN_MOST` or fewer round somebody who stands on open, level ground
//!   all stand clear of one another (so many always have a free place).
//!
//! `cargo +nightly fuzz run mob_ring` is the coverage-guided run.

use super::mobs::{
    chase_bound, draw_on_plate, draw_player, in_swimming_depth, template, where_a_mob_may_be,
    with_a_door_between, with_perches,
};
use super::*;
use crate::world::aoi;
use crate::world::doors::DOOR_CLOSE_SECS;
use crate::world::entity::spread::{self, CROWDED_M, SPACING_M};
use crate::world::entity::{feet_step, ActiveCc, CcKind, EnemyState, Entity};
use crate::world::zones::MobTemplate;
use crate::world::MOB_STUCK_SECS;
use protocol::world::{EntityId, ENEMY_ID_BASE};

/// How long a ring is played: long enough for the mobs to come, sort
/// themselves, be scattered by a player who moves and sort themselves again.
const MAX_RING_TICKS: u32 = 2_400;
/// The players' ids on the mobs' lists.
const PLAYER: EntityId = 1;
const OTHER: EntityId = 2;
/// The mobs' ids: the same in every ring and every process. Who gives way to
/// whom between two that began in one tick, and when each looks, go by its
/// id, so a ring played from its bytes is the ring that failed.
const FIRST_MOB: EntityId = ENEMY_ID_BASE + 100;
/// The attack state's own reach, as the mob soak has it.
const REACH_SLACK: f32 = 1.2;
/// A ring that has not changed for this long has made its room (above). Ten
/// mobs each walk at most `FURTHEST_M` at half the slowest pace (seven
/// seconds), one after another at the very worst, with the looks between.
const SETTLED_TICKS: u32 = 800;
/// The walk a mob makes room at, written out here again: half its pace, and
/// 2.5 m a second at the most. (A change to the server's numbers is then a
/// decision made twice.)
const WALK_SHARE: f32 = 0.5;
const WALK_MOST: f32 = 2.5;
/// A mob whose step to make room is at least this long took the walk in its
/// head step for step (`spread::head_stride`), so nothing but a change cuts
/// its walk short.
const HEAD_STEP_M: f32 = 0.04;
/// What the looks of one tick may ask of the walking rule, what one look
/// may, and how many may look in one tick, written out here again
/// (`spread::TICK_STEPS_MOST`, `LOOK_STEPS_MOST`, `LOOKS_A_TICK_MOST`).
const TICK_ASKS_MOST: usize = 640;
const LOOK_ASKS_MOST: usize = 320;
const TICK_LOOKS_MOST: usize = 6;
/// The most a step to make room may change the footing by, written out here
/// again (`spread::LEVEL_M`).
const LEVEL_MOST_M: f32 = 0.3;
/// A jump, written out here again: 7 m a second up and 20 m a second squared
/// down, so fourteen ticks off the ground and 1.225 m at its top.
const HOP_TICKS: u32 = 14;
const JUMP_LIFT_M: f32 = 1.225;
/// Two radii no further apart than this are one ring.
const SAME_RING_M: f32 = 0.02;
/// How far round somebody the ground is looked at to call it open and level,
/// and how many round them at the most are then held to standing clear of
/// one another. Four that were there first shut at most 5.2 of a ring's 6.3
/// radians between them (1.29 each, at the worst distance from its middle),
/// so the fifth has a place; five can shut all of it.
const OPEN_M: f32 = 3.0;
const OPEN_MOST: usize = 5;
/// Within this of its place a mob has arrived.
const ARRIVED_M: f32 = 0.0011;
/// How far inside the reach it strikes from a mob keeps its target, on their
/// feet and at the top of a jump, in every step of making room, written out
/// here again (`spread::ALOFT_SLACK_M`).
const ALOFT_SLACK_M: f32 = 0.02;
/// How near its target a mob's straight walk from its place must bring it:
/// their bodies touching, and a hand.
const TOUCHING_M: f32 = 2.0 * BODY_RADIUS + 0.1;

/// What the rings did, so the test can require that they reached the rules.
#[derive(Debug, Default, Clone, Copy)]
pub struct RingReport {
    /// Rings played.
    pub rings: u64,
    pub ticks: u64,
    /// Swings at a player.
    pub swings: u64,
    /// Mob-ticks spent striking (in the attack, its target in reach).
    pub striking: u64,
    /// Ticks in which two strikers at one target stood nearer than
    /// `CROWDED_M`.
    pub crowded: u64,
    /// Steps taken to make room, each one taken back by the mob's own feet.
    pub steps: u64,
    /// Of those, the steps of a snared mob.
    pub snared_steps: u64,
    /// Walks to make room begun.
    pub walks: u64,
    /// Of those, the walks to a place on the widest ring its reach allows
    /// (it stood well inside it), and on the tighter ring.
    pub on_widest: u64,
    pub on_tight: u64,
    /// Walks that ended on their place.
    pub arrived: u64,
    /// Of those, the ones with nothing changed on the way, held to "it faces
    /// its target from there".
    pub faced: u64,
    /// Walks cut short by something that had changed.
    pub cut_short: u64,
    /// Walks of a slow mob cut short with nothing changed (its strides see
    /// less than its steps).
    pub cut_short_slow: u64,
    /// Crowded pairs with a held mob (rooted, stunned, mezzed) in them,
    /// counted every tick: it stood.
    pub held_crowded: u64,
    /// Steps to make room that crossed the edge of an AOI cell.
    pub crossed: u64,
    /// Ticks with mobs striking at both players.
    pub two_rings: u64,
    /// Times a mob that was striking turned on the other player.
    pub turned: u64,
    /// What the looks asked of the walking rule, in all and in one tick.
    pub asked: u64,
    pub asked_most: u64,
    /// The most that looked for a place in one tick.
    pub looks_most: u64,
    /// Walks dropped for another place in the same tick (the target had
    /// stepped away and it was time to look).
    pub replaced: u64,
    /// Walks the mob's own turn ended (its attack broken off).
    pub broken_off: u64,
    /// Walks that ended on their place with nothing changed while their
    /// target was in the air of a hop for some of the way.
    pub hopped_walks: u64,
    /// Mob-ticks in which a mob that had made its room stood on its place
    /// with its target in the air of a hop: held to striking on.
    pub placed_aloft: u64,
    /// Crowded pairs with a striker lined up on a doorway ahead of it in
    /// them, counted every tick: held to standing still.
    pub lined_up_crowded: u64,
    /// The rings in which that happened (counted as each ring is added).
    pub door_fights: u64,
    /// Of those pairs, the ones in which the mob lined up is the later of the
    /// two at their target: it is the one that would give way, so it is the
    /// rule that holds it and not its standing. And the rings with one.
    pub lined_up_gives_way: u64,
    pub door_gates: u64,
    /// Walks begun by a mob that struck on through a jump where it stood: no
    /// hop on the spot may break its attack off while the walk lasts.
    pub hop_proof_walks: u64,
    /// Steps to make room that ended within a hand of the furthest a jump
    /// allows, and steps of a mob that did not strike on through a jump
    /// where it stood (held to: the top of the jump no further from it).
    pub aloft_near: u64,
    pub aloft_past: u64,
    /// What a jump of a target's decided (`spread::Held`: the same asked as
    /// if they did not jump, the answer was yes): places passed over before
    /// any walk to them, strides of walks in the head not taken, walks in
    /// the head that ended where it would not do, and steps of a mob's feet
    /// not taken (each ended a walk).
    pub jump_places: u64,
    pub jump_strides: u64,
    pub jump_ends: u64,
    pub jump_steps: u64,
    /// Times somebody stepped aside a second time a moment after the first.
    pub second_steps: u64,
    /// Times somebody stepped back from a mob on its walk to just past what a
    /// jump allows (and hopped, unless afloat).
    pub backed_off: u64,
    /// Walks begun by a mob standing in a doorway; with a doorway ahead of it
    /// (one it took up on its way to about where its target stands, and had
    /// not lined up on); within two paces of swimming depth; and within three
    /// of the plate's edge. And walks that ended a hand or more higher or
    /// lower than they began.
    pub from_doorway: u64,
    pub doorway_ahead: u64,
    pub by_water: u64,
    pub by_edge: u64,
    pub sloped: u64,
    /// Rings at rest with `OPEN_MOST` or fewer round somebody on open, level
    /// ground: each held to standing clear of one another.
    pub open_small: u64,
    /// Rings at rest with more than that, up to ten, round somebody on open,
    /// level ground; and of those, the ones with nobody in another.
    pub open_big: u64,
    pub open_big_sorted: u64,
    /// Chases held to the mob soak's bound, in mob-ticks.
    pub chasing: u64,
    /// Rings that came to rest (`SETTLED_TICKS` unchanged) at least once.
    pub settled: u64,
    /// Of those, the rings at rest with every striker `CROWDED_M` clear of
    /// the others at its target.
    pub sorted: u64,
    /// And of those, the ones with six or more round one target.
    pub sorted_big: u64,
    /// The rings at rest unsorted whose crowded mobs strike at somebody on a
    /// top or afloat: nobody's feet walk at them, so no place faces them.
    pub unsorted_perched: u64,
    /// The longest any ring went on making room after it last changed, ticks.
    pub longest_unrest: u32,
    /// Rings ended because a mob left the plate.
    pub off_plate: u64,
}

impl RingReport {
    pub fn add(&mut self, r: &RingReport) {
        self.rings += r.rings;
        self.ticks += r.ticks;
        self.swings += r.swings;
        self.striking += r.striking;
        self.crowded += r.crowded;
        self.steps += r.steps;
        self.snared_steps += r.snared_steps;
        self.walks += r.walks;
        self.on_widest += r.on_widest;
        self.on_tight += r.on_tight;
        self.arrived += r.arrived;
        self.faced += r.faced;
        self.cut_short += r.cut_short;
        self.cut_short_slow += r.cut_short_slow;
        self.held_crowded += r.held_crowded;
        self.crossed += r.crossed;
        self.two_rings += r.two_rings;
        self.turned += r.turned;
        self.asked += r.asked;
        self.asked_most = self.asked_most.max(r.asked_most);
        self.looks_most = self.looks_most.max(r.looks_most);
        self.replaced += r.replaced;
        self.broken_off += r.broken_off;
        self.hopped_walks += r.hopped_walks;
        self.placed_aloft += r.placed_aloft;
        self.lined_up_crowded += r.lined_up_crowded;
        self.door_fights += r.door_fights + u64::from(r.rings == 1 && r.lined_up_crowded > 0);
        self.lined_up_gives_way += r.lined_up_gives_way;
        self.door_gates += r.door_gates + u64::from(r.rings == 1 && r.lined_up_gives_way > 0);
        self.hop_proof_walks += r.hop_proof_walks;
        self.aloft_near += r.aloft_near;
        self.aloft_past += r.aloft_past;
        self.jump_places += r.jump_places;
        self.jump_strides += r.jump_strides;
        self.jump_ends += r.jump_ends;
        self.jump_steps += r.jump_steps;
        self.second_steps += r.second_steps;
        self.backed_off += r.backed_off;
        self.from_doorway += r.from_doorway;
        self.doorway_ahead += r.doorway_ahead;
        self.by_water += r.by_water;
        self.by_edge += r.by_edge;
        self.sloped += r.sloped;
        self.open_small += r.open_small;
        self.open_big += r.open_big;
        self.open_big_sorted += r.open_big_sorted;
        self.chasing += r.chasing;
        self.settled += r.settled;
        self.sorted += r.sorted;
        self.sorted_big += r.sorted_big;
        self.unsorted_perched += r.unsorted_perched;
        self.longest_unrest = self.longest_unrest.max(r.longest_unrest);
        self.off_plate += r.off_plate;
    }
}

/// Since when a mob has struck at somebody without a break: the soak's own
/// book of it. A break is a tick it did not strike in, another target, or its
/// attack begun again.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Began {
    target: EntityId,
    entered: Instant,
    tick: u32,
}

/// A walk to make room, as things stood when the mob set off.
#[derive(Debug, Clone, Copy)]
struct SetOff {
    place: Vec3f,
    /// Where the mob stood.
    from: Vec3f,
    /// Where its target stood.
    target_at: Vec3f,
    doors_moved: u32,
    pace: f32,
    began: Began,
    /// Something has changed since, in some tick of the walk: its pace, a
    /// hold, a door, where its target stands, its attack.
    changed: bool,
    /// Its target was in the air of a hop in some tick of it.
    hopped: bool,
    /// It struck on through a jump where it set off.
    hop_proof: bool,
}

/// A mob that has made its room: it arrived on its place with nothing
/// changed on the way.
#[derive(Debug, Clone, Copy)]
struct Placed {
    target: EntityId,
    /// Where its target stood, and stands for as long as this holds.
    target_at: Vec3f,
    began: Began,
    /// Where the mob stands.
    pos: Vec3f,
}

struct Ring {
    terrain: Terrain,
    mobs: HashMap<EntityId, Entity>,
    /// The mobs' ids, lowest first: the order they take their turns in.
    order: Vec<EntityId>,
    /// The players, and where each is: where they stand, or over it in the
    /// air of a hop.
    players: Vec<(EntityId, Vec3f)>,
    /// Where each stands: the soak's own book of it.
    stands: Vec<(EntityId, Vec3f)>,
    /// How many ticks each has been off the ground in a hop.
    hops: Vec<Option<u32>>,
    /// How many more hops each takes after the one they are in, and in how
    /// many ticks each next takes off.
    hops_left: Vec<u8>,
    hop_in: Vec<Option<u32>>,
    /// A second step aside each is to take, and in how many ticks.
    step_in: Vec<Option<(u32, Vec3f)>>,
    /// How many more times the players of this ring step back from a mob on
    /// its walk and hop (`back_off`: what somebody would do to pull a mob
    /// about), and the tick from which the next may be.
    backs_off: u32,
    back_off_from: u32,
    start: Instant,
    tick: u32,
    /// The doors standing open, and the tick each was opened on.
    open_since: HashMap<u16, u32>,
    /// How many times a door has opened or shut.
    doors_moved: u32,
    /// Who was striking at whom after the last tick, and for how many ticks
    /// they, the players, the doors and who is held have all been the same.
    strikers: Vec<(EntityId, EntityId)>,
    unchanged: u32,
    /// The last tick anybody stepped aside in, counted from the last change.
    unrest: u32,
    /// Something changed in this tick other than the mobs' own steps.
    stirred: bool,
    was_settled: bool,
    /// Who has struck at whom, and since when.
    began: HashMap<EntityId, Began>,
    /// The walk each mob is on.
    walks: HashMap<EntityId, SetOff>,
    /// The mobs that have made their room and stand on it.
    placed: HashMap<EntityId, Placed>,
    /// The mob soak's chase clock, one a mob: when its present chase began,
    /// how far off its target was then, and its pace.
    chases: HashMap<EntityId, (u32, f32, f32)>,
    report: RingReport,
}

/// Everything about a mob that the making of room must leave as it was.
fn held_by(e: &Entity) -> String {
    let mut threat: Vec<(EntityId, u32)> =
        e.threat.iter().map(|(k, v)| (*k, v.to_bits())).collect();
    threat.sort_unstable();
    format!(
        "{:?}",
        (
            (e.stuck, e.held_carry, e.held_by_ground, e.drawn_off),
            (e.clean_since, e.cut_off, e.detour, e.held_at_door),
            (e.shuns, e.through, e.came_through, e.target_at),
            (e.target, e.state, e.last_attack_at, e.state_entered_at),
            (e.hp.to_bits(), threat, e.spawn_pos, e.yaw.is_finite()),
            &e.route,
        )
    )
}

fn is_held(e: &Entity) -> bool {
    e.is_rooted() || e.is_stunned() || e.is_mezzed()
}

/// A mob's strongest snare, as a share of its pace.
fn snare_of(e: &Entity) -> f32 {
    e.active_cc
        .iter()
        .filter_map(|c| match c.kind {
            CcKind::Snare { factor_pct } => Some(f32::from(factor_pct) / 100.0),
            _ => None,
        })
        .fold(0.0, f32::max)
}

/// A mob's pace as the soak works it out: its speed, less its snare.
fn pace_of(e: &Entity) -> f32 {
    e.mob.speed * (1.0 - snare_of(e))
}

/// The step a mob makes room by, as the soak works it out.
fn walk_step(e: &Entity) -> f32 {
    (pace_of(e) * WALK_SHARE).min(WALK_MOST) * TICK_DT.as_secs_f32()
}

/// The very same spot.
fn same(a: Vec3f, b: Vec3f) -> bool {
    a.x == b.x && a.y == b.y && a.z == b.z
}

/// Whether a mob's own feet walk straight from `from` at somebody at `to`, in
/// strides of `stride`, until their bodies would touch.
fn walks_at(terrain: &Terrain, from: Vec3f, to: Vec3f, stride: f32) -> bool {
    let mut at = from;
    for _ in 0..400 {
        let left = at.xz_distance_to(to) - TOUCHING_M;
        if !(left > 0.001) {
            return true;
        }
        let Some(next) = feet_step(terrain, at, at.step_toward(to, stride.min(left))) else {
            return false;
        };
        at = next;
    }
    false
}

/// How high over the ground somebody is `k` ticks into a hop.
fn hop_lift(k: u32) -> f32 {
    let t = k as f32 * TICK_DT.as_secs_f32();
    (7.0 * t - 10.0 * t * t).max(0.0)
}

/// Whether the ground round somebody standing at `at` is open and level for
/// `OPEN_M`: they stand on the ground, and every spot round them is on the
/// plate, level with them, dry, clear of every solid and every top, in no
/// doorway and in sight of them.
fn open_round(terrain: &Terrain, at: Vec3f) -> bool {
    const GRID: f32 = 0.5;
    const LEVEL: f32 = 0.02;
    /// What a body steps up onto.
    const STEP: f32 = 0.5;
    if on_a_top(terrain, at.x, at.z, at.y) || (terrain.ground(at.x, at.z) - at.y).abs() > LEVEL {
        return false;
    }
    let obstacles = terrain.obstacles();
    let n = (OPEN_M / GRID).ceil() as i32;
    for i in -n..=n {
        for j in -n..=n {
            let (x, z) = (at.x + i as f32 * GRID, at.z + j as f32 * GRID);
            if (x - at.x).hypot(z - at.z) > OPEN_M + GRID {
                continue;
            }
            let p = P2::new(x, z);
            let open = terrain.on_plate(x, z)
                && (terrain.ground(x, z) - at.y).abs() <= LEVEL
                && terrain.float_height(x, z).is_none()
                && obstacles.is_free_at(p, BODY_RADIUS, Span::on_foot(at.y))
                && obstacles
                    .top_under(p, BODY_RADIUS, at.y + STEP)
                    .is_none_or(|top| top <= at.y + LEVEL)
                && !obstacles.in_doorway(p, at.y, BODY_RADIUS)
                && terrain.can_see(Vec3f { x, y: at.y, z }, at);
            if !open {
                return false;
            }
        }
    }
    true
}

/// Whether any spot `far` metres from `at`, one of eight ways, is `what`.
fn any_round(at: Vec3f, far: f32, what: impl Fn(f32, f32) -> bool) -> bool {
    (0..8).any(|k| {
        let way = k as f32 * std::f32::consts::TAU / 8.0;
        what(at.x + far * way.cos(), at.z + far * way.sin())
    })
}

impl Ring {
    fn now(&self) -> Instant {
        self.start + TICK_DT * self.tick
    }

    fn secs(ticks: u32) -> f32 {
        ticks as f32 * TICK_DT.as_secs_f32()
    }

    /// Where the player `id` stands.
    fn at(players: &[(EntityId, Vec3f)], id: EntityId) -> Option<Vec3f> {
        players.iter().find(|(p, _)| *p == id).map(|(_, at)| *at)
    }

    /// Where the one a mob is after stands.
    fn target_at(players: &[(EntityId, Vec3f)], e: &Entity) -> Option<Vec3f> {
        e.target.and_then(|t| Self::at(players, t))
    }

    fn strikes(players: &[(EntityId, Vec3f)], e: &Entity) -> bool {
        Self::target_at(players, e).is_some_and(|at| {
            e.state == EnemyState::Attack
                && e.is_alive()
                && e.pos.distance_to(at) <= e.melee_range() * REACH_SLACK
        })
    }

    /// How far somebody who stands at `stands` gets from a mob at `pos` in a
    /// jump on the spot: the further of on their feet and at the top of it.
    fn furthest_in_a_jump(pos: Vec3f, stands: Vec3f) -> f32 {
        let top = Vec3f {
            y: stands.y + JUMP_LIFT_M,
            ..stands
        };
        pos.distance_to(stands).max(pos.distance_to(top))
    }

    /// The doors that have stood open long enough shut, or wait for whoever is
    /// in the doorway; and none shuts on a mob or a player.
    fn shut_doors(&mut self) {
        let obstacles = self.terrain.obstacles();
        let mut bodies: Vec<Vec3f> = self.order.iter().map(|id| self.mobs[id].pos).collect();
        bodies.extend(self.players.iter().map(|(_, at)| *at));
        let free = |at: Vec3f| obstacles.is_free_at(P2::of(at), BODY_RADIUS, Span::on_foot(at.y));
        let was_free: Vec<bool> = bodies.iter().map(|at| free(*at)).collect();
        let passers: Vec<Passer> = bodies.iter().map(|at| Passer::standing(*at)).collect();
        let tick = self.tick;
        let mut shut = 0;
        self.open_since.retain(|&id, since| {
            let open_for = (tick - *since) as f32 * TICK_DT.as_secs_f32();
            if open_for < DOOR_CLOSE_SECS || doorway_held(obstacles, id, &passers) {
                return true;
            }
            assert!(obstacles.set_open(id, false), "door {id} was shut already");
            shut += 1;
            false
        });
        self.stirred |= shut > 0;
        self.doors_moved += shut;
        for (at, was) in bodies.into_iter().zip(was_free) {
            assert!(
                !was || free(at),
                "a door shut on a body at {at:?}\non {:?}",
                self.terrain
            );
        }
    }

    fn step(&mut self) {
        self.shut_doors();
        // A second step aside that has fallen due.
        for i in 0..self.players.len() {
            if let Some((wait, to)) = self.step_in[i] {
                if wait == 0 {
                    self.move_player(i, to);
                    self.report.second_steps += 1;
                } else {
                    self.step_in[i] = Some((wait - 1, to));
                }
            }
        }
        // In a ring whose players have the habit: a step back from a mob on
        // its walk, and a hop, with nothing else of theirs pending.
        for i in 0..self.players.len() {
            if self.backs_off == 0
                || self.tick < self.back_off_from
                || self.step_in[i].is_some()
                || self.hops[i].is_some()
                || self.hop_in[i].is_some()
            {
                continue;
            }
            let Some(to) = self.back_off(i) else {
                continue;
            };
            self.move_player(i, to);
            self.report.backed_off += 1;
            self.backs_off -= 1;
            self.back_off_from = self.tick + BACK_OFF_EVERY_TICKS;
            // Somebody afloat does not jump.
            if self.terrain.float_height(to.x, to.z).is_none()
                || on_a_top(&self.terrain, to.x, to.z, to.y)
            {
                self.hop_in[i] = Some(BACK_OFF_HOP_TICKS);
            }
        }
        // Whoever is hopping goes up and comes down where they stand.
        for i in 0..self.players.len() {
            if let Some(wait) = self.hop_in[i] {
                self.hop_in[i] = wait.checked_sub(1);
                if wait == 0 && self.hops[i].is_none() {
                    self.hops[i] = Some(0);
                }
            }
            if let Some(k) = self.hops[i] {
                let k = k + 1;
                self.hops[i] = (k < HOP_TICKS).then_some(k);
                // Down again, they stand where they stood, to the last bit.
                let lift = if k < HOP_TICKS { hop_lift(k) } else { 0.0 };
                self.players[i].1.y = self.stands[i].1.y + lift;
                if self.hops[i].is_none() && self.hops_left[i] > 0 {
                    self.hops_left[i] -= 1;
                    self.hops[i] = Some(0);
                }
            }
        }
        let now = self.now();
        let dt = TICK_DT.as_secs_f32();
        let terrain = &self.terrain;
        let players = &self.players;
        let stands = &self.stands;
        let tick = self.tick;
        self.report.ticks += 1;

        // Every mob's own turn, as the mob soak plays one.
        for id in &self.order {
            let Some(mob) = self.mobs.get_mut(id) else {
                continue;
            };
            let (before, state_before, whom_before) = (mob.pos, mob.state, mob.target);
            let free_before = terrain.obstacles().is_free_at(
                P2::of(before),
                BODY_RADIUS,
                Span::on_foot(before.y),
            );
            // No door is wall to a mob that stands in its doorway (the mob
            // soak's rule): making room never leaves one there.
            if let Some(goal) = Self::target_at(players, mob) {
                assert!(
                    !matches!(state_before, EnemyState::Chase | EnemyState::Attack)
                        || !mob.walled_in_a_doorway(terrain, goal),
                    "tick {tick}: a door is wall to mob {id} standing in its doorway at \
                     {before:?} ({state_before:?}, shunning {:?}), its target at {goal:?}\non \
                     {terrain:?}",
                    mob.shuns
                );
            }
            let stuck_for = mob.stuck.map(|c| now.duration_since(c.since).as_secs_f32());
            let events = mob.tick_ai(players, &[], &[], dt, now, terrain);
            let (after, state) = (mob.pos, mob.state);
            if let Some(door) = mob.held_at_door.take() {
                assert!(
                    mob.mob.opens_doors(),
                    "a mob that opens no doors asked for door {door}"
                );
                // Two mobs held at one door in one tick both ask for it.
                if terrain.obstacles().set_open(door, true) {
                    self.open_since.insert(door, tick);
                    self.doors_moved += 1;
                    self.stirred = true;
                }
            }
            if !terrain.on_plate(after.x, after.z) {
                self.report.off_plate += 1;
                self.tick = MAX_RING_TICKS;
                return;
            }
            let what = || {
                format!(
                    "tick {tick}: mob {id} from {before:?} ({state_before:?}) to {after:?} \
                     ({state:?}), home {:?}, the players at {players:?}\non {terrain:?}",
                    mob.spawn_pos
                )
            };
            let home_floor = terrain.support_vec(mob.spawn_pos, 0.0);
            let warped = state_before == EnemyState::Leash
                && after.distance_to(home_floor) < 1e-4
                && stuck_for.is_some_and(|s| s >= MOB_STUCK_SECS - 1e-3);
            where_a_mob_may_be(
                terrain,
                before,
                after,
                free_before,
                warped,
                mob.mob.speed,
                &what,
            );
            if let Some(hit) = events.hit {
                let Some(struck) = Self::at(players, hit.target) else {
                    panic!("a swing at {}, who is nobody, {}", hit.target, what());
                };
                let reach = after.distance_to(struck);
                assert!(
                    reach <= mob.melee_range() * REACH_SLACK + 0.01,
                    "a swing from {reach:.2} m, past the mob's reach, {}",
                    what()
                );
                self.report.swings += 1;
            }
            if whom_before != mob.target && state_before == EnemyState::Attack {
                self.report.turned += 1;
            }

            // The chase's clock, as the mob soak keeps it: a chase of
            // somebody who stands still is over within its bound. A mob that
            // is held or snared is not on it (the mob soak has neither), and
            // one that has turned on somebody else has begun another.
            let hindered = is_held(mob) || snare_of(mob) > 0.0;
            let mut clock = self.chases.remove(id);
            if state != EnemyState::Chase || hindered || whom_before != mob.target {
                clock = None;
            }
            if let (EnemyState::Chase, false, Some(goal)) =
                (state, hindered, Self::target_at(players, mob))
            {
                let (since, dist, pace) =
                    clock.unwrap_or((tick, after.xz_distance_to(goal), pace_of(mob)));
                let bound = chase_bound(dist, pace);
                assert!(
                    Self::secs(tick - since) <= bound,
                    "a chase of a player who has not moved ran past {bound:.1} s ({dist:.1} m \
                     off when it began), {}",
                    what()
                );
                self.report.chasing += 1;
                self.chases.insert(*id, (since, dist, pace));
            }
        }

        // Who has struck at whom, and since when: the soak's own book.
        for id in &self.order {
            let e = &self.mobs[id];
            match e.target.filter(|_| Self::strikes(players, e)) {
                Some(target) => {
                    let fresh = Began {
                        target,
                        entered: e.state_entered_at,
                        tick,
                    };
                    let kept = self.began.entry(*id).or_insert(fresh);
                    if kept.target != target || kept.entered != e.state_entered_at {
                        *kept = fresh;
                    }
                }
                None => {
                    self.began.remove(id);
                }
            }
        }

        // The walks the mobs' own turns ended (an attack broken off), and
        // what has changed for a mob still on its walk since it set off.
        let aloft = |p: EntityId| {
            players
                .iter()
                .position(|(q, _)| *q == p)
                .is_some_and(|i| self.hops[i].is_some())
        };
        // A mob's own turn ends its walk only by breaking off its attack (a
        // change of state, which begins its striking again or ends it).
        let ended: Vec<EntityId> = self
            .walks
            .keys()
            .copied()
            .filter(|id| !self.mobs[id].spread.is_going())
            .collect();
        for id in ended {
            let walk = self.walks.remove(&id);
            assert!(
                walk.is_some_and(|walk| self.began.get(&id) != Some(&walk.began)),
                "tick {tick}: mob {id}'s own turn ended its walk to make room with its attack \
                 unbroken ({:?}), the players at {players:?}\non {terrain:?}",
                self.mobs[&id].state
            );
            // And what broke it off was something that changed: its target
            // gone from where they stood, another target, a hold, its pace,
            // a door. Never a hop on the spot, for a mob that struck on
            // through a jump where it set off: every step since has kept it
            // where it does.
            let e = &self.mobs[&id];
            let unchanged = walk.is_some_and(|walk| {
                !walk.changed
                    && e.target == Some(walk.began.target)
                    && Self::at(stands, walk.began.target)
                        .is_some_and(|at| same(at, walk.target_at))
                    && pace_of(e) == walk.pace
                    && !is_held(e)
                    && walk.doors_moved == self.doors_moved
            });
            assert!(
                !(unchanged && walk.is_some_and(|walk| walk.hop_proof)),
                "tick {tick}: with nothing changed, mob {id}'s attack was broken off on its \
                 walk to make room (at {:?}, {:?}; it set off from {:?} for {:?}), the players \
                 at {players:?} (standing at {stands:?})\non {terrain:?}",
                e.pos,
                e.state,
                walk.map(|walk| walk.from),
                walk.map(|walk| walk.place)
            );
            self.report.broken_off += 1;
        }
        // A mob that has made its room strikes on from it while its target
        // stands where they stood, whatever they do there: a hop takes it
        // neither out of its attack nor off its place.
        self.placed.retain(|id, placed| {
            let e = &self.mobs[id];
            e.target == Some(placed.target)
                && Self::at(stands, placed.target).is_some_and(|at| same(at, placed.target_at))
        });
        for (id, placed) in &self.placed {
            let e = &self.mobs[id];
            assert!(
                self.began.get(id) == Some(&placed.began) && same(e.pos, placed.pos),
                "tick {tick}: mob {id} had made its room at {:?} and its target has not left \
                 {:?}, but it is at {:?} ({:?}, striking since {:?} for {:?}), the players at \
                 {players:?}\non {terrain:?}",
                placed.pos,
                placed.target_at,
                e.pos,
                e.state,
                self.began.get(id),
                placed.began
            );
            if aloft(placed.target) {
                self.report.placed_aloft += 1;
            }
        }
        for (id, walk) in self.walks.iter_mut() {
            let e = &self.mobs[id];
            let stood = e.target.and_then(|t| Self::at(stands, t));
            if pace_of(e) != walk.pace
                || is_held(e)
                || walk.doors_moved != self.doors_moved
                || !stood.is_some_and(|at| same(at, walk.target_at))
                || self.began.get(id) != Some(&walk.began)
            {
                walk.changed = true;
            }
            if e.target.is_some_and(aloft) {
                walk.hopped = true;
            }
        }

        // The making of room, and what it may and may not do.
        struct Was {
            pos: Vec3f,
            held_by: String,
            striking: bool,
            /// Within the reach it strikes from of where its target stands.
            in_reach: bool,
            held: bool,
            going: Option<Vec3f>,
            free: bool,
            /// A doorway it took up on its way to about where its target
            /// stands lies ahead of it, and whether it has lined up on it.
            doorway: Option<bool>,
        }
        let was: HashMap<EntityId, Was> = self
            .mobs
            .iter()
            .map(|(id, e)| {
                (
                    *id,
                    Was {
                        pos: e.pos,
                        held_by: held_by(e),
                        striking: Self::strikes(players, e),
                        in_reach: Self::strikes(stands, e),
                        held: is_held(e),
                        doorway: Self::target_at(stands, e).and_then(|at| e.doorway_ahead(at)),
                        going: e.spread.going_to(),
                        free: terrain.obstacles().is_free_at(
                            P2::of(e.pos),
                            BODY_RADIUS,
                            Span::on_foot(e.pos.y),
                        ),
                    },
                )
            })
            .collect();
        let mut crossed = Vec::new();
        let asked = spread::make_room_all(&mut self.mobs, players, terrain, dt, now, &mut crossed);
        assert!(
            asked.steps <= TICK_ASKS_MOST
                && asked.looks <= TICK_LOOKS_MOST
                && asked.steps <= asked.looks * LOOK_ASKS_MOST,
            "tick {tick}: the making of room asked {asked:?} in one tick\non {terrain:?}"
        );
        self.report.asked += asked.steps as u64;
        self.report.asked_most = self.report.asked_most.max(asked.steps as u64);
        self.report.looks_most = self.report.looks_most.max(asked.looks as u64);
        self.report.jump_places += asked.held.places as u64;
        self.report.jump_strides += asked.held.strides as u64;
        self.report.jump_ends += asked.held.ends as u64;
        self.report.jump_steps += asked.held.steps as u64;
        let in_doorway = |at: Vec3f| {
            terrain
                .obstacles()
                .in_doorway(P2::of(at), at.y, BODY_RADIUS)
        };
        let mut stepped = false;
        let mut owed = 0;
        for id in &self.order {
            let (Some(e), Some(was)) = (self.mobs.get(id), was.get(id)) else {
                continue;
            };
            let what = || {
                format!(
                    "tick {tick}: mob {id} from {:?} to {:?} ({:?}), the players at {players:?} \
                     (standing at {stands:?}), the others at {:?}\non {terrain:?}",
                    was.pos,
                    e.pos,
                    e.state,
                    self.order
                        .iter()
                        .filter(|o| *o != id)
                        .map(|o| (o, self.mobs[o].pos, self.mobs[o].spread.going_to()))
                        .collect::<Vec<_>>()
                )
            };
            assert_eq!(
                held_by(e),
                was.held_by,
                "the making of room changed what holds a mob, {}",
                what()
            );
            // (Into it is no fault: one uphill of somebody in the air of a
            // hop may strike at them there, and step nearer where they stand.)
            assert!(
                !was.in_reach || Self::strikes(stands, e),
                "the making of room took a mob out of the reach it strikes from, {}",
                what()
            );
            let mine = self.began.get(id).copied();
            let target_at = mine.and_then(|b| Self::at(stands, b.target));
            let going = e.spread.going_to();
            // Dropped for another place in this same tick: one walk over and
            // one begun.
            let replaced = matches!((was.going, going), (Some(a), Some(b)) if !same(a, b));
            if replaced {
                self.report.replaced += 1;
            }

            // A walk over: on its place, or cut short, and by what.
            if was.going.is_some() && (going.is_none() || replaced) {
                let Some(walk) = self.walks.remove(id) else {
                    panic!("a walk over that the soak never saw begun, {}", what());
                };
                let nothing_changed = !walk.changed
                    && mine == Some(walk.began)
                    && target_at.is_some_and(|at| same(at, walk.target_at))
                    && walk.doors_moved == self.doors_moved
                    && pace_of(e) == walk.pace
                    && !is_held(e);
                let stride = {
                    let step = walk_step(e);
                    if step >= HEAD_STEP_M {
                        step
                    } else {
                        step * (HEAD_STEP_M / step).ceil()
                    }
                };
                if e.pos.xz_distance_to(walk.place) <= ARRIVED_M {
                    self.report.arrived += 1;
                    if (e.pos.y - walk.from.y).abs() >= 0.1 {
                        self.report.sloped += 1;
                    }
                    if nothing_changed {
                        self.report.faced += 1;
                        if walk.hopped {
                            self.report.hopped_walks += 1;
                        }
                        assert!(
                            !in_doorway(e.pos),
                            "a mob made room into a doorway, {}",
                            what()
                        );
                        assert!(
                            terrain.can_see(e.pos, walk.target_at),
                            "a mob made room to where it does not see its target, {}",
                            what()
                        );
                        assert!(
                            walks_at(terrain, e.pos, walk.target_at, stride),
                            "a mob made room to where its feet do not walk at its target, {}",
                            what()
                        );
                        let top = Vec3f {
                            y: walk.target_at.y + JUMP_LIFT_M,
                            ..walk.target_at
                        };
                        let within = e.melee_range() * REACH_SLACK;
                        assert!(
                            e.pos.distance_to(walk.target_at) <= within
                                && e.pos.distance_to(top) <= within,
                            "a mob made room to where a jump takes its target out of the reach \
                             it strikes from ({} m from the top of it), {}",
                            e.pos.distance_to(top),
                            what()
                        );
                        self.placed.insert(
                            *id,
                            Placed {
                                target: walk.began.target,
                                target_at: walk.target_at,
                                began: walk.began,
                                pos: e.pos,
                            },
                        );
                    }
                } else if nothing_changed {
                    assert!(
                        walk_step(e) < HEAD_STEP_M,
                        "a walk a mob took in its head was cut short with nothing changed \
                         (for {:?}, its target in the air for some of it: {}), {}",
                        walk.place,
                        walk.hopped,
                        what()
                    );
                    self.report.cut_short_slow += 1;
                } else {
                    self.report.cut_short += 1;
                }
            }

            // A walk begun: for whom, and where to.
            if let Some(place) = going.filter(|_| was.going.is_none() || replaced) {
                self.report.walks += 1;
                assert!(
                    was.striking && !was.held,
                    "a mob that is not striking, or is held, set off to make room, {}",
                    what()
                );
                assert!(
                    was.doorway != Some(true),
                    "a mob lined up on a doorway ahead of it set off to make room, {}",
                    what()
                );
                // It has its room no longer: it is off for another.
                self.placed.remove(id);
                let (Some(mine), Some(target_at)) = (mine, target_at) else {
                    panic!("a mob set off at nobody, {}", what());
                };
                // Those that were at its target before it, and where each
                // stands or is going (what the mob saw of them: they had
                // their turn in this tick before it).
                let before_it: Vec<Vec3f> = self
                    .order
                    .iter()
                    .filter(|o| *o != id)
                    .filter_map(|o| {
                        let theirs = self.began.get(o)?;
                        let first =
                            theirs.target == mine.target && (theirs.tick, *o) < (mine.tick, *id);
                        let s = &self.mobs[o];
                        first.then(|| s.spread.going_to().unwrap_or(s.pos))
                    })
                    .collect();
                assert!(
                    before_it
                        .iter()
                        .any(|p| p.xz_distance_to(was.pos) < CROWDED_M + 1e-4),
                    "a mob set off to make room for nobody that was there before it ({before_it:?}), {}",
                    what()
                );
                assert!(
                    before_it
                        .iter()
                        .all(|p| p.xz_distance_to(place) >= SPACING_M - 0.01),
                    "a mob set off for a place that is somebody's who was there before it \
                     ({place:?}; {before_it:?}), {}",
                    what()
                );
                assert!(
                    place.xz_distance_to(target_at) <= e.melee_range() + 1e-3,
                    "a mob set off for a place out of its reach ({place:?}), {}",
                    what()
                );
                // The place is on one of the rings it weighs, from where it
                // stands (a look moves nobody).
                assert!(
                    same(e.pos, was.pos),
                    "a mob moved in the tick it chose a place, {}",
                    what()
                );
                let out = place.xz_distance_to(target_at);
                let rings = e.rings(target_at, JUMP_LIFT_M);
                let on = rings
                    .iter()
                    .position(|ring| ring.is_some_and(|ring| (ring - out).abs() <= SAME_RING_M));
                match on {
                    Some(0) => {}
                    Some(1) => self.report.on_widest += 1,
                    Some(_) => self.report.on_tight += 1,
                    None => panic!(
                        "a mob set off for a place {out} m from its target, on none of the \
                         rings it weighs ({rings:?}), {}",
                        what()
                    ),
                }
                if in_doorway(was.pos) {
                    self.report.from_doorway += 1;
                }
                if was.doorway == Some(false) {
                    self.report.doorway_ahead += 1;
                }
                if any_round(was.pos, 2.0, |x, z| terrain.float_height(x, z).is_some()) {
                    self.report.by_water += 1;
                }
                if any_round(was.pos, 3.0, |x, z| !terrain.on_plate(x, z)) {
                    self.report.by_edge += 1;
                }
                // (A hair inside what the server holds its steps to, so that
                // the soak never takes for hop-proof one the server does not.)
                let hop_proof = Self::furthest_in_a_jump(was.pos, target_at)
                    <= e.melee_range() * REACH_SLACK - ALOFT_SLACK_M - 1e-3;
                if hop_proof {
                    self.report.hop_proof_walks += 1;
                }
                self.walks.insert(
                    *id,
                    SetOff {
                        place,
                        from: was.pos,
                        target_at,
                        doors_moved: self.doors_moved,
                        pace: pace_of(e),
                        began: mine,
                        changed: false,
                        hopped: aloft(mine.target),
                        hop_proof,
                    },
                );
            }

            let step = was.pos.xz_distance_to(e.pos);
            if step == 0.0 && e.pos.y == was.pos.y {
                continue;
            }
            stepped = true;
            self.report.steps += 1;
            if snare_of(e) > 0.0 {
                self.report.snared_steps += 1;
            }
            assert!(
                was.striking && !was.held && was.going.is_some(),
                "the making of room moved a mob that is not striking, is held, or was on its \
                 way nowhere, {}",
                what()
            );
            assert!(
                was.doorway != Some(true),
                "the making of room moved a mob lined up on a doorway ahead of it, {}",
                what()
            );
            let Some(target_at) = target_at else {
                panic!(
                    "the making of room moved a mob with nobody to strike at, {}",
                    what()
                );
            };
            let (far, far_was) = (e.pos.distance_to(target_at), was.pos.distance_to(target_at));
            assert!(
                far <= e.melee_range() + 1e-4 || far <= far_was + 2e-4,
                "making room took a mob out of its reach ({far_was} m to {far} m), {}",
                what()
            );
            // And through a jump of theirs: it goes on striking from where
            // the step ends, or it did not where it stood and the top of
            // their jump is no further from it.
            let within = e.melee_range() * REACH_SLACK - ALOFT_SLACK_M;
            let (high, high_was) = (
                Self::furthest_in_a_jump(e.pos, target_at),
                Self::furthest_in_a_jump(was.pos, target_at),
            );
            let top = Vec3f {
                y: target_at.y + JUMP_LIFT_M,
                ..target_at
            };
            assert!(
                high <= within + 1e-3
                    || (high_was > within - 1e-3
                        && e.pos.distance_to(top) <= was.pos.distance_to(top) + 2e-4),
                "a step to make room took a mob to where a jump takes its target out of the \
                 reach it strikes from ({high_was} m to {high} m from them at the furthest of \
                 it, {within} m allowed), {}",
                what()
            );
            if high_was > within {
                self.report.aloft_past += 1;
            } else if high > within - 0.1 {
                self.report.aloft_near += 1;
            }
            let walk = walk_step(e);
            assert!(
                step <= walk + 1e-4,
                "a step of {step} m to make room (a walk's is {walk} m), {}",
                what()
            );
            assert!(
                (e.pos.y - was.pos.y).abs() <= LEVEL_MOST_M + 1e-4,
                "a step to make room onto other footing ({} m), {}",
                e.pos.y - was.pos.y,
                what()
            );
            assert!(
                terrain.on_plate(e.pos.x, e.pos.z),
                "a step to make room off the plate, {}",
                what()
            );
            assert!(
                !in_doorway(e.pos) || in_doorway(was.pos),
                "a step to make room into a doorway, {}",
                what()
            );
            // The step is one its own feet take, and take back: it is never
            // walked where it could not walk back from.
            let there = feet_step(terrain, was.pos, e.pos);
            assert!(
                there.is_some_and(|p| (p.y - e.pos.y).abs() < 1e-3),
                "a step to make room that the mob's own feet do not take ({there:?}), {}",
                what()
            );
            let back = feet_step(terrain, e.pos, was.pos);
            assert!(
                back.is_some_and(|p| (p.y - was.pos.y).abs() <= 0.02),
                "a step to make room that the mob's own feet do not take back ({back:?}), {}",
                what()
            );
            where_a_mob_may_be(terrain, was.pos, e.pos, was.free, false, e.mob.speed, &what);
            let (old, new) = (
                aoi::cell_for(was.pos.x, was.pos.z),
                aoi::cell_for(e.pos.x, e.pos.z),
            );
            if old != new {
                owed += 1;
                assert!(
                    crossed.contains(&(*id, old, new)),
                    "a step across a cell's edge was not told, {}",
                    what()
                );
            }
        }
        assert_eq!(crossed.len(), owed, "a crossing told that was not made");
        self.report.crossed += owed as u64;

        // Who strikes at whom, who stands in whom, and whether the ring is at
        // rest.
        let strikers: Vec<(EntityId, EntityId)> = self
            .order
            .iter()
            .filter_map(|id| {
                let e = &self.mobs[id];
                Some((*id, e.target.filter(|_| Self::strikes(players, e))?))
            })
            .collect();
        self.report.striking += strikers.len() as u64;
        if players
            .iter()
            .all(|(p, _)| strikers.iter().any(|(_, t)| t == p))
            && players.len() > 1
        {
            self.report.two_rings += 1;
        }
        let mut crowded = false;
        let mut crowded_round: Vec<EntityId> = Vec::new();
        for (i, (a, at)) in strikers.iter().enumerate() {
            for (b, bt) in &strikers[i + 1..] {
                let (a, b) = (&self.mobs[a], &self.mobs[b]);
                // Round two players, two rings: they are nothing to each
                // other.
                if at == bt && a.pos.xz_distance_to(b.pos) < CROWDED_M {
                    crowded = true;
                    crowded_round.push(*at);
                    if is_held(a) || is_held(b) {
                        self.report.held_crowded += 1;
                    }
                    let lined_up = |e: &Entity| {
                        Self::target_at(stands, e)
                            .is_some_and(|at| e.doorway_ahead(at) == Some(true))
                    };
                    if lined_up(a) || lined_up(b) {
                        self.report.lined_up_crowded += 1;
                    }
                    // The later of the two is the one that gives way.
                    let later = |x: &Entity, y: &Entity| match (
                        self.began.get(&x.id),
                        self.began.get(&y.id),
                    ) {
                        (Some(bx), Some(by)) => (bx.tick, x.id) > (by.tick, y.id),
                        _ => false,
                    };
                    if (lined_up(a) && later(a, b)) || (lined_up(b) && later(b, a)) {
                        self.report.lined_up_gives_way += 1;
                    }
                }
            }
        }
        if crowded {
            self.report.crowded += 1;
        }
        // A snared mob counts with the held for this: it makes its room at a
        // crawl, and the ring is not at rest until it has its pace again.
        let held: usize = self
            .mobs
            .values()
            .filter(|e| is_held(e) || snare_of(e) > 0.0)
            .count();
        if strikers != self.strikers || self.stirred || held > 0 {
            self.unchanged = 0;
            self.unrest = 0;
            self.was_settled = false;
        } else {
            self.unchanged += 1;
            if stepped {
                self.unrest = self.unchanged;
                self.report.longest_unrest = self.report.longest_unrest.max(self.unrest);
            }
        }
        self.strikers = strikers;
        self.stirred = false;
        assert!(
            !(stepped && self.unchanged > SETTLED_TICKS),
            "tick {tick}: a ring unchanged for {} ticks is still making room; the mobs at {:?}, \
             the players at {players:?}\non {terrain:?}",
            self.unchanged,
            self.order
                .iter()
                .map(|id| self.mobs[id].pos)
                .collect::<Vec<_>>()
        );
        if self.unchanged == SETTLED_TICKS && self.strikers.len() > 1 && !self.was_settled {
            self.was_settled = true;
            self.report.settled += 1;
            // Round somebody on open, level ground a few have room, every
            // one of them: nobody is left standing in another.
            for (p, at) in stands {
                let round: Vec<EntityId> = self
                    .strikers
                    .iter()
                    .filter(|(_, t)| t == p)
                    .map(|(m, _)| *m)
                    .collect();
                // (One lined up on a doorway ahead of it stands as it is.)
                let able = round.iter().all(|m| {
                    let e = &self.mobs[m];
                    e.doorway_ahead(*at) != Some(true) && snare_of(e) == 0.0
                });
                if round.len() < 2 || !able || !open_round(terrain, *at) {
                    continue;
                }
                if round.len() > OPEN_MOST {
                    // More than are sure of a place each: counted, not held.
                    if round.len() <= 10 {
                        self.report.open_big += 1;
                        let apart = |a: &EntityId, b: &EntityId| {
                            self.mobs[a].pos.xz_distance_to(self.mobs[b].pos)
                        };
                        let sorted = round
                            .iter()
                            .enumerate()
                            .all(|(i, a)| round[i + 1..].iter().all(|b| apart(a, b) >= CROWDED_M));
                        if sorted {
                            self.report.open_big_sorted += 1;
                        }
                    }
                    continue;
                }
                self.report.open_small += 1;
                for (i, a) in round.iter().enumerate() {
                    for b in &round[i + 1..] {
                        let apart = self.mobs[a].pos.xz_distance_to(self.mobs[b].pos);
                        assert!(
                            apart >= CROWDED_M,
                            "tick {tick}: {} round somebody on open, level ground at {at:?} have \
                             come to rest with {a} and {b} {apart} m apart; the mobs at {:?}\non \
                             {terrain:?}",
                            round.len(),
                            round
                                .iter()
                                .map(|m| (m, self.mobs[m].pos, self.began.get(m).map(|b| b.tick)))
                                .collect::<Vec<_>>()
                        );
                    }
                }
            }
            let perched = |p: &EntityId| {
                Self::at(stands, *p).is_some_and(|at| {
                    on_a_top(terrain, at.x, at.z, at.y)
                        || terrain.float_height(at.x, at.z).is_some()
                })
            };
            if crowded && crowded_round.iter().all(perched) {
                self.report.unsorted_perched += 1;
            }
            if !crowded {
                self.report.sorted += 1;
                let most = players
                    .iter()
                    .map(|(p, _)| self.strikers.iter().filter(|(_, t)| t == p).count())
                    .max()
                    .unwrap_or(0);
                if most >= 6 {
                    self.report.sorted_big += 1;
                }
            }
        }
        self.tick += 1;
    }

    /// Where `which` steps back to from the first mob that is on its walk to
    /// make room at them: away from it and a little against the way it is
    /// going (`BACK_OFF_ASIDE_M`), so far that the top of a jump of theirs
    /// is a hair past what its steps are held to (`BACK_OFF_PAST_M`) while
    /// they are within its reach on their feet. On level ground the next
    /// step of a walk round its own ring, or outward, then takes it further
    /// from them: within its reach, and one a jump would take it out of its
    /// attack by. (Straight away from it, every further step round where
    /// they stood brought it nearer, and was taken.) `None` with no such
    /// mob, or no such spot within half a metre (the walk would be dropped).
    fn back_off(&self, which: usize) -> Option<Vec3f> {
        let player = self.players[which].0;
        let stands = self.stands[which].1;
        self.order.iter().find_map(|id| {
            let e = &self.mobs[id];
            if e.target != Some(player) {
                return None;
            }
            let place = e.spread.going_to()?;
            let reach = e.melee_range();
            let up = stands.y + JUMP_LIFT_M - e.pos.y;
            let aloft = reach * REACH_SLACK - ALOFT_SLACK_M + BACK_OFF_PAST_M;
            let flat = (aloft * aloft - up * up).max(0.0).sqrt();
            // Where they stand, moved against the way the mob is going; then
            // out along the line from the mob through that, to `flat` off.
            let (gx, gz) = (place.x - e.pos.x, place.z - e.pos.z);
            let going = gx.hypot(gz);
            if !(going > 0.05) {
                return None;
            }
            let (ax, az) = (
                stands.x - gx / going * BACK_OFF_ASIDE_M,
                stands.z - gz / going * BACK_OFF_ASIDE_M,
            );
            let (dx, dz) = (ax - e.pos.x, az - e.pos.z);
            let off = dx.hypot(dz);
            let to = Vec3f {
                x: e.pos.x + dx / off * flat,
                y: stands.y,
                z: e.pos.z + dz / off * flat,
            };
            let moved = to.xz_distance_to(stands);
            let on_their_feet = flat.hypot(stands.y - e.pos.y);
            if !(off > 0.1
                && flat > off
                && (0.02..=0.5).contains(&moved)
                && on_their_feet <= reach - 0.01)
            {
                return None;
            }
            stood(&self.terrain, to)
        })
    }

    /// A player goes elsewhere, or a pace aside: a chase of them starts its
    /// clock again.
    fn move_player(&mut self, which: usize, to: Vec3f) {
        let Some(player) = self.players.get_mut(which) else {
            return;
        };
        player.1 = to;
        let moved = player.0;
        self.stands[which].1 = to;
        self.hops[which] = None;
        self.hops_left[which] = 0;
        self.hop_in[which] = None;
        self.step_in[which] = None;
        self.stirred = true;
        for (id, mob) in &self.mobs {
            if mob.target == Some(moved) {
                self.chases.remove(id);
            }
        }
    }
}

/// `asked`, where a player may come to stand: clear of solids as a login is,
/// afloat over swimming depth, and on the plate.
fn stood(terrain: &Terrain, asked: Vec3f) -> Option<Vec3f> {
    let mut to = terrain.obstacles().place(terrain, asked);
    if let Some(float) = terrain.float_height(to.x, to.z) {
        if to.y <= float {
            to.y = float;
        }
    }
    terrain.on_plate(to.x, to.z).then_some(to)
}

/// A shuffle is this share of a step aside: 5 to 20 cm.
const SHUFFLE_SHARE: f32 = 0.2;
/// How far past what a mob's steps are held to somebody steps back from it
/// (`Ring::back_off`): inside the reach it strikes from still, by as much.
/// And how far against the way the mob is going they step as they do.
const BACK_OFF_PAST_M: f32 = 0.01;
const BACK_OFF_ASIDE_M: f32 = 0.08;
/// How many ticks after a step back they hop, how long they leave it until
/// the next, and how many times the players of a ring with the habit do it
/// (one ring in five has it; after that the ring is left to sort itself).
const BACK_OFF_HOP_TICKS: u32 = 3;
const BACK_OFF_EVERY_TICKS: u32 = 40;
const BACK_OFF_TIMES: u32 = 12;

/// A spot `aside` quarter metres from `from`, one of sixteen ways.
fn aside_of(u: &mut arbitrary::Unstructured, from: Vec3f, most: u8) -> arbitrary::Result<Vec3f> {
    let aside = f32::from(u.int_in_range(1..=most)?) * 0.25;
    let way = f32::from(u.int_in_range(0..=15u8)?) * std::f32::consts::TAU / 16.0;
    Ok(Vec3f {
        x: from.x + aside * way.cos(),
        y: from.y,
        z: from.z + aside * way.sin(),
    })
}

/// The ground with a wall across the way from `home` to `player`, a pace or
/// two before the player, and a door in it straight before them or a little
/// to one side: whoever comes for them from `home` comes within reach of them
/// at the wall, in the doorway, or (where it met the door a little to one
/// side and lined up on it) on its way through. They strike from the doorway
/// in one another, where no place is and no step goes; and one lined up on
/// the doorway stands as it is.
fn with_a_door_before(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
    home: Vec3f,
    player: Vec3f,
) -> arbitrary::Result<Terrain> {
    let (dx, dz) = (player.x - home.x, player.z - home.z);
    if u.len() < DOOR_BYTES || dx.hypot(dz) < 6.0 {
        return Ok(terrain.clone());
    }
    let along_x = dz.abs() > dx.abs();
    let way = *u.choose(&[0.55f32, 0.55, 1.0, 1.7])?;
    // (Nearer than 0.55 m the wall would stand in them.)
    let back = 0.6 + f32::from(u.int_in_range(0..=7u8)?) * 0.2;
    let aside = f32::from(u.int_in_range(-8..=8i8)?) * 0.25;
    let wall = DoorWall {
        at: if along_x {
            (player.x + aside, player.z - back * dz.signum())
        } else {
            (player.x - back * dx.signum(), player.z + aside)
        },
        way,
        wings: f32::from(u.int_in_range(8..=16u8)?) * 0.5,
        along_x,
    };
    Ok(with_door_walls(terrain, &[wall]))
}

fn play(u: &mut arbitrary::Unstructured, ring: &mut Ring) -> arbitrary::Result<()> {
    while ring.tick < MAX_RING_TICKS {
        // A stand of two to twenty seconds, or of a minute (long enough for
        // any ring to come to rest), then something happens.
        let stand = if u.ratio(1u8, 2u8)? {
            1_400
        } else {
            u.int_in_range(40..=400u32)?
        };
        for _ in 0..stand {
            if ring.tick >= MAX_RING_TICKS {
                return Ok(());
            }
            ring.step();
        }
        let which = u.int_in_range(0..=ring.players.len() - 1)?;
        let mob = u.int_in_range(0..=ring.order.len() - 1)?;
        // Somebody afloat does not jump.
        let hops = |ring: &Ring| {
            let at = ring.stands[which].1;
            ring.terrain.float_height(at.x, at.z).is_none()
                || on_a_top(&ring.terrain, at.x, at.z, at.y)
        };
        match u.int_in_range(0..=8u8)? {
            // Somewhere else altogether.
            0 => {
                let to = draw_player(u, &ring.terrain)?;
                ring.move_player(which, to);
            }
            // A pace or two aside: the ring was round where they stood. And
            // half the time a hop or two a little after, while the mobs are
            // on their way to their new places.
            1 | 2 => {
                let asked = aside_of(u, ring.stands[which].1, 8)?;
                if let Some(to) = stood(&ring.terrain, asked) {
                    ring.move_player(which, to);
                    if u.ratio(1u8, 2u8)? && hops(ring) {
                        ring.hop_in[which] = Some(u.int_in_range(4..=60u32)?);
                        ring.hops_left[which] = u.int_in_range(0..=2u8)?;
                    }
                    // And one time in four one of the mobs is snared as they
                    // go: it makes its room at the pace it has left.
                    if u.ratio(1u8, 4u8)? {
                        let factor_pct = *u.choose(&[30u8, 60])?;
                        if let Some(mob) = ring.order.get(mob).and_then(|id| ring.mobs.get_mut(id))
                        {
                            mob.apply_cc(ActiveCc {
                                kind: CcKind::Snare { factor_pct },
                                remaining: 20.0,
                            });
                        }
                    }
                }
            }
            // A pace aside, and another a moment after, while the mobs are
            // on their way to their new places: a quarter or a half metre
            // (they walk on, round where the ring was), or more (the place is
            // dropped for another). One time in three the second is only a
            // shuffle, a hand or two: the walks go on, and a step of one may
            // then be within its reach and one a jump would take it out of.
            7 | 8 => {
                let asked = aside_of(u, ring.stands[which].1, 8)?;
                if let Some(to) = stood(&ring.terrain, asked) {
                    ring.move_player(which, to);
                    let wait = u.int_in_range(12..=48u32)?;
                    let mut again = aside_of(u, to, 4)?;
                    if u.ratio(1u8, 3u8)? {
                        again.x = to.x + (again.x - to.x) * SHUFFLE_SHARE;
                        again.z = to.z + (again.z - to.z) * SHUFFLE_SHARE;
                    }
                    if let Some(again) = stood(&ring.terrain, again) {
                        ring.step_in[which] = Some((wait, again));
                    }
                }
            }
            // A hop on the spot, or a few: nothing has changed.
            6 => {
                if hops(ring) && ring.hops[which].is_none() {
                    ring.hops[which] = Some(0);
                    ring.hops_left[which] = u.int_in_range(0..=3u8)?;
                }
            }
            // One of the mobs is held a while.
            3 => {
                let kind = *u.choose(&[CcKind::Root, CcKind::Stun, CcKind::Mez])?;
                let remaining = f32::from(u.int_in_range(1..=12u8)?);
                if let Some(mob) = ring.order.get(mob).and_then(|id| ring.mobs.get_mut(id)) {
                    mob.apply_cc(ActiveCc { kind, remaining });
                    ring.stirred = true;
                }
            }
            // Or snared.
            4 => {
                let factor_pct = *u.choose(&[30u8, 60, 90])?;
                let remaining = f32::from(u.int_in_range(2..=20u8)?);
                if let Some(mob) = ring.order.get(mob).and_then(|id| ring.mobs.get_mut(id)) {
                    mob.apply_cc(ActiveCc {
                        kind: CcKind::Snare { factor_pct },
                        remaining,
                    });
                    ring.stirred = true;
                }
            }
            // Or the other player takes it off the one it is at (a taunt, a
            // heal it hates more): it turns on them, striking or not.
            _ => {
                let Some(mob) = ring.order.get(mob).and_then(|id| ring.mobs.get_mut(id)) else {
                    continue;
                };
                let other = ring
                    .players
                    .iter()
                    .map(|(p, _)| *p)
                    .find(|p| Some(*p) != mob.target);
                if let Some(other) = other {
                    let most = mob.threat.values().copied().fold(0.0f32, f32::max);
                    mob.threat.insert(other, most * 2.0 + 10.0);
                    // Its attack is broken off whether it gets to them or
                    // not: one past its leash it turns from again in the
                    // same tick, back on whom it was at, and chases.
                    let id = mob.id;
                    ring.placed.remove(&id);
                    if let Some(walk) = ring.walks.get_mut(&id) {
                        walk.changed = true;
                    }
                    ring.stirred = true;
                }
            }
        }
    }
    Ok(())
}

/// One ring from the fuzzer's bytes (above). Panics on a broken rule.
pub fn mob_ring(data: &[u8]) -> RingReport {
    let mut input = arbitrary::Unstructured::new(data);
    ring_from(&mut input).unwrap_or_default()
}

fn ring_from(input: &mut arbitrary::Unstructured) -> arbitrary::Result<RingReport> {
    // One ring in five is played on an open, level plate with nothing on it
    // but, as often as not, the wall and its door: there every one of a few
    // has room, and the soak holds them to it (`open_round`). The rest are
    // on the mob soak's grounds.
    let terrain = if input.ratio(1u8, 5u8)? {
        Terrain::flat(12, 10.0, 0.0)
    } else {
        let ground = draw_ground(input)?;
        with_perches(input, ground)?
    };
    // A home as a spawn has it: on the plate, dry, clear of every solid.
    let home = |input: &mut arbitrary::Unstructured, terrain: &Terrain| {
        let (x, z) = draw_on_plate(input, terrain)?;
        let at = terrain.obstacles().place(
            terrain,
            Vec3f {
                x,
                y: terrain.ground(x, z),
                z,
            },
        );
        let fit = !in_swimming_depth(terrain, at)
            && terrain.on_plate(at.x, at.z)
            && terrain
                .obstacles()
                .is_free_at(P2::of(at), BODY_RADIUS, Span::on_foot(at.y));
        Ok::<_, arbitrary::Error>(fit.then_some(at))
    };
    let Some(first) = home(input, &terrain)? else {
        return Ok(RingReport::default());
    };
    let count = input.int_in_range(2..=10u8)?;
    // From one spot (a camp pulled together comes down one line) or each from
    // its own.
    let together = input.ratio(2u8, 3u8)?;
    let mut homes = vec![first];
    for _ in 1..count {
        let at = if together {
            Some(first)
        } else {
            home(input, &terrain)?
        };
        homes.extend(at);
    }
    let mut speeds = Vec::with_capacity(homes.len());
    let one_speed = *input.choose(&[1.5f32, 2.5, 3.0, 4.5, 6.0])?;
    let same_speed = input.ratio(1u8, 2u8)?;
    for _ in &homes {
        speeds.push(if same_speed {
            one_speed
        } else {
            *input.choose(&[1.5f32, 2.5, 3.0, 4.5, 6.0])?
        });
    }
    let player = draw_player(input, &terrain)?;
    let mut players = vec![(PLAYER, player)];
    // One ring in three has a second player: beside the first, so that their
    // rings run into each other, or anywhere.
    if input.ratio(1u8, 3u8)? {
        let other = if input.ratio(2u8, 3u8)? {
            let asked = aside_of(input, player, 14)?;
            stood(&terrain, asked)
        } else {
            Some(draw_player(input, &terrain)?)
        };
        players.extend(other.map(|at| (OTHER, at)));
    }
    let opens_doors = input.ratio(1u8, 2u8)?;
    // One ring in six is fought at a door (and by mobs that open one).
    let at_a_door = input.ratio(1u8, 6u8)?;
    let opens_doors = opens_doors || at_a_door;
    let walled = if at_a_door {
        with_a_door_before(input, &terrain, first, player)?
    } else {
        with_a_door_between(input, &terrain, first, player)?
    };
    let clear = homes
        .iter()
        .chain(players.iter().map(|(_, at)| at))
        .all(|at| {
            walled
                .obstacles()
                .is_free_at(P2::of(*at), BODY_RADIUS, Span::on_foot(at.y))
        });
    let terrain = if clear { walled } else { terrain };
    let start = Instant::now();
    let mut mobs = HashMap::new();
    for (k, (home, speed)) in homes.into_iter().zip(speeds).enumerate() {
        let template = MobTemplate {
            opens_doors: Some(opens_doors),
            assist: None,
            ..template(speed, 10.0)
        };
        let mut mob = Entity::from_spawn(0, home, template, start);
        mob.id = FIRST_MOB + k as EntityId;
        // Pulled: one of the players hit it.
        let whom = if players.len() > 1 && input.ratio(1u8, 2u8)? {
            OTHER
        } else {
            PLAYER
        };
        mob.threat.insert(whom, 10.0);
        mob.target = Some(whom);
        mob.transition(EnemyState::Chase, start);
        mobs.insert(mob.id, mob);
    }
    let mut order: Vec<EntityId> = mobs.keys().copied().collect();
    order.sort_unstable();
    let mut ring = Ring {
        terrain,
        mobs,
        order,
        stands: players.clone(),
        hops: vec![None; players.len()],
        hops_left: vec![0; players.len()],
        hop_in: vec![None; players.len()],
        step_in: vec![None; players.len()],
        backs_off: 0,
        back_off_from: 0,
        players,
        start,
        tick: 0,
        open_since: HashMap::new(),
        doors_moved: 0,
        strikers: Vec::new(),
        unchanged: 0,
        unrest: 0,
        stirred: false,
        was_settled: false,
        began: HashMap::new(),
        walks: HashMap::new(),
        placed: HashMap::new(),
        chases: HashMap::new(),
        report: RingReport {
            rings: 1,
            ..RingReport::default()
        },
    };
    // One ring in five has players who step back from a mob on its walk.
    if input.ratio(1u8, 5u8)? {
        ring.backs_off = BACK_OFF_TIMES;
    }
    let _ = play(input, &mut ring);
    Ok(ring.report)
}

#[cfg(test)]
mod tests {
    use rand::{RngCore, SeedableRng};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Random rings (above): several mobs on one player or two through their
    /// real AI step and the making of room. In every tick of every one each
    /// mob is where a mob may be; the making of room moves only a mob that is
    /// striking, by steps its own feet take and take back, keeps it in its
    /// reach, on its footing, on the plate, out of doorways and water, and
    /// touches nothing of what holds it; a mob gives way only to those that
    /// were at its target before it, and faces its target from the place it
    /// makes for; and a ring left alone comes to rest. More on request, the
    /// first ones the same: `PD_SOAK_RINGS=20000 cargo test --release
    /// random_rings`. A failure prints the ring's bytes;
    /// `PD_SOAK_RING_HEX=<bytes>` plays that one alone.
    #[test]
    fn random_rings_never_break_the_rules_of_making_room() {
        if let Ok(asked) = std::env::var("PD_SOAK_RING_HEX") {
            let bytes: Vec<u8> = asked
                .as_bytes()
                .chunks(2)
                .filter_map(|pair| {
                    std::str::from_utf8(pair)
                        .ok()
                        .and_then(|h| u8::from_str_radix(h, 16).ok())
                })
                .collect();
            println!("{:?}", super::mob_ring(&bytes));
            return;
        }
        const EVERY_DAY: usize = 400;
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x0050_445f_5249_4e47);
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        let mut total = super::RingReport::default();
        let rings = std::env::var("PD_SOAK_RINGS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(EVERY_DAY, |asked| asked.max(EVERY_DAY));
        for i in 0..rings {
            buf.clear();
            buf.resize(128 + (rng.next_u32() as usize) % 400, 0);
            rng.fill_bytes(&mut buf);
            let r = match std::panic::catch_unwind(|| super::mob_ring(&buf)) {
                Ok(r) => r,
                Err(why) => {
                    eprintln!("ring {i} failed; PD_SOAK_RING_HEX={}", hex(&buf));
                    std::panic::resume_unwind(why);
                }
            };
            total.add(&r);
        }
        println!("{total:?}");
        // The soak means nothing if the mobs never stood in one another,
        // never stepped aside and never came to rest; nor if nobody hopped
        // while a mob was on its walk or stood on its place, no walk went to
        // the widest ring or the tighter one, none was cut short, broken off
        // or dropped for another, none began in a doorway, by the water, by
        // the plate's edge or on a slope, no step was taken near the
        // furthest a jump allows or by a mob already past it, a jump of the
        // target's never decided anything (no place passed over for it, no
        // stride of a walk in the head and no step of a mob's feet refused
        // for it alone, nobody stepping back from a mob on its walk), and no
        // ring stood on open ground.
        // Not every ring can sort itself: most of these grounds are cliffs,
        // water, solids and plates a few paces wide on purpose, a mob hemmed
        // in by them stands, those at a door fight from the doorway, and ten
        // fit round one target at the most. One in three must.
        //
        // Three things are counted and not asked for here. A striker lined
        // up on a doorway ahead of it that stands in another (`door_fights`)
        // takes a mob that met a shut door askew and came within reach on its
        // way through: a few rings in four thousand, so it is asked of a long
        // run only. In most of those the mob lined up is the one that was
        // there first, which gives way to nobody and would stand whatever
        // the rule; the ones where it is the later of the two, and the rule
        // is what holds it, are counted apart (`door_gates`). A walk begun
        // with a doorway ahead that the mob had not lined up on
        // (`doorway_ahead`) has not come up in thirty thousand rings.
        // `only_a_doorway_it_has_lined_up_on_holds_it` and
        // `out_of_a_doorway_it_may_walk` hold all three by hand.
        // And a fourth: a walk in the head that came to its place and stood
        // where a jump would take it out of its attack (`jump_ends`) takes a
        // place under a top the walk passes under, which these grounds have
        // few of; `a_place_under_a_deck_is_asked_where_the_walk_to_it_ends`
        // holds it by hand.
        let enough = total.rings > 200
            && total.ticks > 400_000
            && total.swings > 15_000
            && total.striking > 800_000
            && total.crowded > 50_000
            && total.walks > 300
            && total.steps > 5_000
            && total.held_crowded > 3_000
            && total.crossed > 3
            && total.settled > 80
            && total.sorted * 3 > total.settled
            && total.sorted_big > 5
            && total.snared_steps > 50
            && total.on_widest > 8
            && total.on_tight > 30
            && total.arrived > 300
            && total.faced > 300
            && total.cut_short > 4
            && total.broken_off > 2
            && total.replaced > 1
            && total.second_steps > 50
            && total.placed_aloft > 500
            && (rings < 4_000 || total.door_fights > 0)
            && (rings < 20_000 || total.door_gates > 0)
            && total.hop_proof_walks > 100
            && total.aloft_near > 1_000
            && total.aloft_past > 400
            && total.jump_places > 2_000
            && total.jump_strides > 400
            && total.jump_steps > 15
            && total.backed_off > 20
            && total.hopped_walks > 15
            && total.from_doorway > 2
            && total.by_water > 30
            && total.by_edge > 80
            && total.sloped > 100
            && total.open_small > 4
            && total.two_rings > 20_000
            && total.turned > 5
            && total.chasing > 100_000
            && total.asked > 100_000
            && total.asked_most as usize > super::TICK_ASKS_MOST / 2
            && total.looks_most as usize > super::TICK_LOOKS_MOST / 2;
        assert!(
            enough,
            "the rings did not go where the rules bite: {total:?}"
        );
    }
}
