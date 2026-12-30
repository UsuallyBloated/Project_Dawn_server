//! Making room: creatures that strike at one target stand round it, not
//! inside one another.
//!
//! A mob stops where it first comes within reach of its target
//! (`tick_chase`), and nothing in a mob's step knows that another mob is
//! there, so a camp pulled together came to rest on one spot and fought from
//! it. Here a mob that stands on the place of one that was at that target
//! before it walks a few paces round its target to a free place and fights on
//! from there. WoW's creatures do this (AzerothCore's `MoveCircleChecks`);
//! EverQuest's did not.
//!
//! It must never become a way for a player to move a mob where they want it,
//! or to buy a second of free blows. So:
//!
//! - Only a mob that is striking makes room: in `Attack`, alive, its target
//!   within the reach it strikes from, not rooted, stunned or mezzed, and
//!   not lined up on a doorway it took up on its way to about where they
//!   stand.
//! - Every step is one the walking rule takes whole and takes back
//!   (`sidestep`): nothing solid touched, level footing, dry, on the plate,
//!   no doorway entered, no further from its target than its reach; and the
//!   same step the other way is whole too. So a walk never leads where it
//!   could not walk back from: down a bank too steep to climb, off a top,
//!   over a ledge. A step that is not all of that is not taken and the walk
//!   is over.
//! - A place is one it faces its target from (`faces`): it sees them, and
//!   the straight walk at them from there is one a body takes as the doors
//!   stand. So never the far side of a wall's end, a fence, a shut door or
//!   a ditch, where it would strike through what it could not follow them
//!   past.
//! - And one it goes on striking from while they jump
//!   (`strikes_through_a_jump`): `tick_attack` measures to where its target
//!   is, so from a place too far out or too far below them every hop would
//!   take them out of its attack, bring it a step in after them, and have it
//!   walk out again: a mob moved to and fro at will, its swings late. It is
//!   asked of where the walk to the place ends: up a stair, on the tread it
//!   would stand on; under a deck, on the ground under it. Every step of
//!   the way there is held to the same (`sidestep`): one that strikes on
//!   through a jump where it stands takes no step to where it would not,
//!   and one that does not (its chase ended at the edge of its reach, or
//!   below them) takes none that leaves the top of their jump further from
//!   it.
//! - It walks round its target, not across them (`round_toward`).
//! - The whole walk is taken in its head first (`walks_round`): a mob sets
//!   off only for a place it gets to, so one hemmed in stands still and does
//!   not fidget at a wall.
//! - What it may cost is bounded: what one look may ask of the walking rule
//!   (`LOOK_STEPS_MOST`), what all the looks of one tick may
//!   (`TICK_STEPS_MOST`), how many may look in one tick
//!   (`LOOKS_A_TICK_MOST`), and how many places one look weighs against one
//!   another (`BEFORE_MOST`: a creature with more than that before it at its
//!   target does not look). Beside that, a creature on its walk asks two
//!   steps of the rule a tick, as any creature that walks asks its step,
//!   and a look asks where a body could stand over each place it weighs
//!   (`stands_somewhere`: ten lookups a place at the most, twenty-four
//!   places).
//! - Nothing of what judges whether a mob can get to its target (the stuck
//!   clock, what it used of its second, its way along a wall, its doors) is
//!   written, and its swings come when they would have: `tick_attack` is
//!   untouched. Only the cached look at its own walk is dropped, since it
//!   was taken from where the mob no longer stands.
//!
//! Who moves is settled by who was there first: a mob gives way only to those
//! that have been striking at that target, without a break, longer than it
//! (the lower id between two that began in one tick). So places are handed
//! out in one fixed order, nobody moves on account of a later arrival, and a
//! ring once sorted stands still.
//!
//! A ring is laid round where its target stands (`stands_at`): the floor
//! under somebody in the air of a jump. So a hop on the spot sizes no ring
//! wrong, and it takes no creature out of its attack, on its walk or on its
//! place, that it would not have taken out of it where the walk began
//! (above). One still where its chase ended, at the very edge of its reach
//! or below its target, a hop may bring a step nearer, as it always could:
//! that is `tick_attack`'s, and nothing here.
//!
//! What it does not do:
//!
//! - About ten fit round one target at an ordinary reach. The rest stand
//!   where they came to rest, in one another, as all of them did before.
//! - A walk cut short (its target a pace aside, a root, a door) leaves the
//!   mob where it had got to, on the way round. Only the place it set off
//!   for was one it faces its target from: behind a post or a fence's end
//!   on the way it may not, as a mob whose chase ended there would not. And
//!   a walk that goes on after its target has moved a little
//!   (`TARGET_SHIFT_M`) ends on a place that was chosen for where they
//!   stood.
//! - A creature on its place has no more to spare than one whose chase
//!   ended there. Its target a pace further off and then a hop, and it is
//!   out of its attack and a step nearer (`tick_attack`'s rule again);
//!   crowded where that leaves it, it makes room again. The ring is laid
//!   for where they stand, not for where they might step to.
//! - A place is faced as the doors stand. Through an open door that its own
//!   chase holds to be wall (`Entity::shuns`: one it came through, or found
//!   led nowhere) it may face them from beside the doorway, as it struck at
//!   them through that doorway from where it stood.
//! - A look weighs the nearest places first and asks only so much. Where
//!   the walks to the nearer ones are long and come to nothing (round a post
//!   that stands at the end of one; to a place with a top over it that the
//!   creature cannot get onto, which is asked like any footing there until
//!   the walk shows otherwise), a slow creature can have nothing left for
//!   the place that would do, and its next look asks the same again: it
//!   stands where it is. (A look that went on where the last one stopped
//!   would mend that. Not built.)
//! - Those that fight from a doorway stand as they came: no place is in a
//!   doorway and no step goes into one. So does one lined up on a doorway,
//!   until its chase has taken it through or let the doorway go (its target
//!   three paces from where they stood when it took the doorway up), though
//!   they have come out to its side of the door meanwhile: a pace aside, its
//!   chase would run at the frame.
//! - Round a target on a top, up a bank or afloat, the places level with
//!   the mob that are within its reach are few, and most stand as they came.
//!   Round somebody who stands more than about 0.6 m above it (at an
//!   ordinary reach) there are none: from any of them a jump would take
//!   them out of the reach it strikes from.

use super::super::aoi::{self, Cell};
use super::super::obstacles::{Span, BODY_RADIUS, P2};
use super::super::terrain::{Terrain, DECK_EPS};
use super::{secs, target_pos, EnemyState, Entity, STRIKES_WITHIN};
use crate::world::connection::Vec3f;
use protocol::world::{EntityId, IdKind};
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::time::Instant;

/// How far apart two creatures on one target stand, middle to middle. Bodies
/// are `BODY_RADIUS` wide, so 0.8 m is touching; a little air reads better.
pub const SPACING_M: f32 = 1.0;
/// Nearer than this to a place it gives way to, a creature goes for room. A
/// little under `SPACING_M`, the distance its new place is chosen at, so that
/// one that has just made room is not a hair short of it and off again.
pub const CROWDED_M: f32 = 0.9;
/// The furthest round its target a creature goes for room in one walk,
/// measured along the ring: to the far side of the ring an ordinary reach
/// makes (1.7 m, 5.3 m half way round), so that the last of a pile finds the
/// last free place. A creature with a longer reach goes no further than this.
pub const FURTHEST_M: f32 = 5.5;
/// The share of its pace a creature makes room at: a walk, not a run.
pub const PACE_SHARE: f32 = 0.5;
/// And the most, metres a second, however fast it runs.
pub const PACE_MOST: f32 = 2.5;
/// A creature whose step is shorter than this (metres a tick: snared to a
/// crawl, or one that does not move at all) does not set off.
const STEP_LEAST: f32 = 0.005;
/// How often a creature in a fight looks whether it stands on another, at
/// the least; a little longer by its id (`LOOK_APART_SECS`), so that a pile
/// does not look all in one tick for ever after.
pub const LOOK_EVERY_SECS: f32 = 0.4;
const LOOK_APART_SECS: f32 = 0.05;
/// How long it leaves it after finding no place it can walk to, at the least
/// (and a little longer by its id).
pub const NOWHERE_SECS: f32 = 3.0;
const NOWHERE_APART_SECS: f32 = 0.125;
/// The stride of a walk taken in its head is the creature's own step, so the
/// walk it then takes is that walk again, step for step, and is cut short
/// only by something that has changed since (its target a pace aside, a
/// door, a snare). A step shorter than this (a snared creature's: a walk
/// round the ring would be hundreds of them) is taken several at a time, the
/// fewest whole steps that make this much. (The walk it then takes asks
/// every one of its own steps again, so a stride that sees a little less
/// changes nothing but where it stops.) The slowest creature there is runs
/// at 1.8 m a second and makes room at 0.045 m a tick, so every creature
/// that is not snared takes its own steps in its head.
const HEAD_STRIDE_M: f32 = 0.04;
/// The most one look may ask of the walking rule (`one_way`), over every
/// place it weighs: the walk to the furthest place there is and back again
/// in its head (`FURTHEST_M` in strides of `HEAD_STRIDE_M`, each asked both
/// ways), and a little for the places nearer that it could not walk to.
pub const LOOK_STEPS_MOST: usize = 320;
/// The most all the looks of one tick may ask of it together, however many
/// stand in one another. A look is begun only with a whole look's steps left
/// to the tick (it would otherwise be cut short, and find nowhere to go
/// where there was somewhere); a creature whose look does not fit looks in a
/// later tick.
pub const TICK_STEPS_MOST: usize = 640;
/// The most creatures that look for a place in one tick. A look weighs the
/// places of those on its target against one another (`places_round`: up to
/// `BEFORE_MOST` that were there before it, and as many that came after),
/// which the steps above do not count; the rest look in a later tick.
pub const LOOKS_A_TICK_MOST: usize = 6;
/// A creature with more than this many before it at its target does not look
/// for a place, and a look weighs no more than this many of those that came
/// after it. Round an ordinary reach about ten fit, so past these there is no
/// place left on any ring it weighs; and what a look costs in weighing places
/// against one another grows with the square of their number, which nothing
/// else here bounds (a train of two hundred is a thing players make).
pub const BEFORE_MOST: usize = 32;
/// The most a step of the walk may change the height of its footing. A drop
/// off a ledge or a top is more, and is not taken: below its target a mob may
/// be out of reach of it, and the server would have made the perch itself.
pub const LEVEL_M: f32 = 0.3;
/// How high over their floor somebody in the air of a jump may be: what a
/// jump lifts, and a hand. Higher than that they are falling, or flying.
const HOP_M: f32 = crate::world::fall::JUMP_LIFT + 0.1;
/// A step that takes a creature out of its reach must take it no further
/// from its target; this much further is rounding and no more.
const NO_FURTHER_M: f32 = 1e-4;
/// A target that has moved this far since a place was chosen has left the
/// ring the place was on, and the place is dropped.
pub const TARGET_SHIFT_M: f32 = 0.5;
/// A target no further than this from where it stood when a place was chosen
/// has not moved.
const TARGET_STILL_M: f32 = 0.001;
/// Within this of its place a creature has arrived. The last step of a walk
/// is straight onto the place, so this is slack for rounding and no more: a
/// creature whose steps are shorter than the strides it took the walk by in
/// its head (`HEAD_STRIDE_M`) ends where that walk ended, on the place, and
/// not a step of its own short of it, where nothing was asked. (At a
/// centimetre, it stopped up to a centimetre short.)
const ARRIVED_M: f32 = 0.001;
/// The nearest to its target a place is: a hair over `SPACING_M`, so that a
/// place straight out from the target is clear of one standing on the
/// target's very spot. A creature inside this comes out to it when it has to
/// move at all.
const RING_LEAST_M: f32 = 1.05;
/// Further than this from its ring, a creature is not on it, and the place
/// straight out (or in) from where it stands is one to weigh.
const OFF_RING_M: f32 = 0.05;
/// The share of its flat reach a ring lies at, at the most: a place on the
/// very edge of reach would be out of it at the first hair of slope.
const RING_SHARE: f32 = 0.95;
/// From its place a creature must have its target, on their feet and at the
/// top of a jump, this far inside the reach it strikes from: its walk ends on
/// its place to a hair (`ARRIVED_M`), and a hair for rounding.
const ALOFT_SLACK_M: f32 = 0.02;
/// And the widest ring is laid this far inside that reach, measured to the
/// top of a jump, so that the places on it level with the creature pass.
const ALOFT_RING_SLACK_M: f32 = 0.05;
/// How many places on a ring it weighs before it leaves that ring: the
/// nearest ones may all lie in a wall or in the water.
const PLACES_TRIED: usize = 8;
/// The share of its ring a second, tighter ring lies at, tried when no place
/// on the first can be walked to. On a hillside the places up and down the
/// slope from its target are out of reach on a wide ring (reach is measured
/// in three dimensions) and within it on a tight one.
const TIGHT_SHARE: f32 = 0.7;
/// A tighter ring is tried only where it is at least this much tighter.
const TIGHT_LEAST_M: f32 = 0.15;
/// How near its target the straight walk from a place must bring a creature
/// for it to face them from there: their bodies touching, and a hand.
const FACES_WITHIN_M: f32 = 2.0 * BODY_RADIUS + 0.1;
/// Past the edge of another's room by this much of a turn, so that a place
/// beside it is clear of it and not on its edge.
const EDGE_ANGLE: f32 = 0.02;
/// The turn between one creature's spare angle and the next id's: the golden
/// angle, which never lines two of them up.
const GOLDEN_ANGLE: f32 = 2.399_963;
/// Slack in "clear of another's place": a place chosen `EDGE_ANGLE` past the
/// edge is clear by more than this.
const CLEAR_SLACK: f32 = 0.001;
/// Two places no further apart than this are one place.
const SAME_SPOT_M: f32 = 0.001;

/// Where a creature is making room to, when it next looks for room, and how
/// long it has been at its target.
#[derive(Debug, Clone, Copy, Default)]
pub struct Spread {
    going: Option<Going>,
    look_at: Option<Instant>,
    /// Whom it is striking at, and since when without a break.
    since: Option<(EntityId, Instant)>,
}

/// A place chosen, and where the target stood when it was.
#[derive(Debug, Clone, Copy)]
struct Going {
    place: Vec3f,
    target_at: Vec3f,
}

impl Spread {
    /// It is striking at nobody (a change of state, its target gone or out
    /// of the reach it strikes from): its walk is over wherever it had got
    /// to, and when it strikes again it has only begun.
    pub(super) fn stop(&mut self) {
        *self = Spread::default();
    }

    /// Whether it is on its way to a place.
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn is_going(&self) -> bool {
        self.going.is_some()
    }

    /// The place it is on its way to, on the ground plane (its height is the
    /// creature's own when it chose it).
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn going_to(&self) -> Option<Vec3f> {
        self.going.map(|g| g.place)
    }

    /// Where it counts as standing, for the others: the place it is walking
    /// to, or where it is.
    fn place_or(&self, pos: Vec3f) -> Vec3f {
        self.going.map_or(pos, |g| g.place)
    }

    /// Since when it has struck at `target` without a break: from `now`, if
    /// it has only begun at them (it struck at nobody, or at somebody else,
    /// whose ring its place and its looks were for).
    fn striking_since(&mut self, target: EntityId, now: Instant) -> Instant {
        match self.since {
            Some((at, since)) if at == target => since,
            _ => {
                *self = Spread {
                    since: Some((target, now)),
                    ..Spread::default()
                };
                now
            }
        }
    }
}

/// What a look may still ask of the walking rule, what it has asked, and what
/// a jump of the target's decided on the way (`Held`).
#[derive(Debug, Clone, Copy)]
struct Steps {
    left: usize,
    spent: usize,
    held: Held,
}

impl Steps {
    fn of(most: usize) -> Self {
        Steps {
            left: most,
            spent: 0,
            held: Held::default(),
        }
    }

    /// `one_way`, if there is a step left to ask.
    fn one_way(&mut self, terrain: &Terrain, from: Vec3f, to: Vec3f) -> Option<Vec3f> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        self.spent += 1;
        one_way(terrain, from, to)
    }
}

/// One creature striking at a target, as the others on that target see it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Striker {
    id: EntityId,
    target: EntityId,
    /// Where its target is.
    target_at: Vec3f,
    since: Instant,
    /// Where it counts as standing (`Spread::place_or`).
    place: Vec3f,
}

/// Where a creature's target is, where they stand (`stands_at`), and how high
/// over that a jump takes them (`jump_lift`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Aim {
    at: Vec3f,
    stands: Vec3f,
    lift: f32,
}

/// What the making of room may still do in this tick, and what a jump of a
/// target's has decided in it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tick {
    /// What its looks may still ask of the walking rule.
    steps: usize,
    /// How many creatures may still look for a place.
    looks: usize,
    held: Held,
}

/// What the making of room did in one tick: what its looks asked of the
/// walking rule (at most `TICK_STEPS_MOST`), how many looked for a place
/// (at most `LOOKS_A_TICK_MOST`), and what a jump of a target's decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asked {
    pub steps: usize,
    pub looks: usize,
    pub held: Held,
}

/// How often a jump of its target's was what decided: the same was asked as
/// if they did not jump (`Entity::strikes_through_a_jump` with no lift), and
/// then the answer was yes. Counted for the soak: steps taken near the
/// furthest a jump allows say only that the rule was near, these that it
/// bit. Round a target that does not jump (a pet) nothing is counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Held {
    /// Places passed over before any walk to them was taken in the head
    /// (`stands_somewhere`), with somewhere to stand over them that would
    /// have done but for the jump.
    pub places: usize,
    /// Strides of walks in the head that were not taken, and would have
    /// been but for the jump.
    pub strides: usize,
    /// Walks in the head that came to their place and stood where it would
    /// have done but for the jump.
    pub ends: usize,
    /// Steps on its feet that were not taken, and would have been but for
    /// the jump: each ended a walk.
    pub steps: usize,
}

impl Held {
    fn add(&mut self, more: Held) {
        self.places += more.places;
        self.strides += more.strides;
        self.ends += more.ends;
        self.steps += more.steps;
    }
}

fn flat(v: Vec3f) -> P2 {
    P2::new(v.x, v.z)
}

/// How high over where they stand a jump takes `target`: only a player jumps.
fn jump_lift(target: EntityId) -> f32 {
    if IdKind::of(target) == IdKind::Player {
        crate::world::fall::JUMP_LIFT
    } else {
        0.0
    }
}

/// Where somebody who stands at `stands` is at the top of a jump `lift` high.
fn top_of_jump(stands: Vec3f, lift: f32) -> Vec3f {
    Vec3f {
        y: stands.y + lift,
        ..stands
    }
}

/// Whether a step that takes a creature from `was` metres from a point to
/// `is` metres from it leaves the creature no worse placed: no further from
/// the point (to a rounding), and not from within `past` of it to beyond.
/// (The rounding alone, a step at a time, would be a way across that line.)
fn no_worse(is: f32, was: f32, past: f32) -> bool {
    is <= was + NO_FURTHER_M && (is <= past || was > past)
}

/// Whether a body that came to stand over `place` could be standing where
/// `will_do` holds: on the ground there, or on any top there that a body
/// stands on. Which of them a walk ends on depends on the way it came (a top
/// more than a step over its feet is out of their reach, and under one high
/// enough over its head it walks: `Terrain::footing`), so before the walk is
/// taken all of them are asked.
///
/// The place itself is asked. A walk ends within a millimetre of it
/// (`ARRIVED_M`), and the edge of a top can fall in that millimetre.
fn stands_somewhere(
    terrain: &Terrain,
    place: Vec3f,
    mut will_do: impl FnMut(Vec3f) -> bool,
) -> bool {
    /// More tops than this over one spot, and one of them is taken to do.
    const TOPS_MOST: usize = 8;
    let stood = |y: f32| Vec3f { y, ..place };
    let ground = terrain.ground(place.x, place.z);
    if will_do(stood(ground)) {
        return true;
    }
    let obstacles = terrain.obstacles();
    let (mut below, mut asked) = (f32::MAX, 0);
    loop {
        match obstacles.stand_top(flat(place), below) {
            Some(top) if top > ground => {
                if asked == TOPS_MOST || will_do(stood(top)) {
                    return true;
                }
                asked += 1;
                below = top.next_down();
            }
            _ => return false,
        }
    }
}

/// Where `target`, who is at `at`, stands: on the floor under them while
/// they are in the air of a jump (no higher over it than `HOP_M`), and where
/// they are otherwise (on their floor, afloat, falling from a height). A ring
/// is laid round where its target stands, so a hop on the spot ends no walk
/// and sizes no ring. Laid round where they are, every hop ended the walks
/// under way, and a creature that looked in that half second sized its ring
/// by a target a pace up in the air.
///
/// The floor is the one a player's body comes down to, its width counted
/// (`Terrain::landing_floor`, the movement step's own): somebody who stands
/// across a gap between two crates stands on the crates, not in the gap under
/// their middle. Only a player jumps; a pet is where its feet are.
fn stands_at(terrain: &Terrain, target: EntityId, at: Vec3f) -> Vec3f {
    if IdKind::of(target) != IdKind::Player {
        return at;
    }
    let floor = terrain.landing_floor(at.x, at.z, at.y, 0.0);
    // Over swimming depth they float, unless what is under them is a top
    // that stands out of the water.
    let afloat = terrain
        .float_height(at.x, at.z)
        .is_some_and(|float| !(floor > float));
    let over = at.y - floor;
    if !afloat && over > DECK_EPS && over <= HOP_M {
        Vec3f { y: floor, ..at }
    } else {
        at
    }
}

/// The stride of the walk a creature whose step is `step` takes in its head
/// (`HEAD_STRIDE_M`).
fn head_stride(step: f32) -> f32 {
    if step >= HEAD_STRIDE_M {
        step
    } else {
        step * (HEAD_STRIDE_M / step).ceil()
    }
}

/// `a - b` turned into (-PI, PI].
fn turn(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(TAU);
    if d > PI {
        d - TAU
    } else {
        d
    }
}

/// Whether `p` is at least `by` from every one of `places`.
fn clear_of(p: P2, places: &[P2], by: f32) -> bool {
    places.iter().all(|o| !(p.dist_to(*o) < by))
}

/// One step on foot from `from` to `to`, taken whole or not at all: where a
/// body stands after it, or `None`. Whole is: nothing solid turns it (a shut
/// door is solid), its footing is level with the last (`LEVEL_M`) and one a
/// foot may step to, it is dry, and the body has room where it comes to stand
/// (its head too: what hangs lower than a body's height over its new footing
/// is in its way, and a step that rises under something is one its head has
/// room for, asked as a creature's own feet ask it).
fn one_way(terrain: &Terrain, from: Vec3f, to: Vec3f) -> Option<Vec3f> {
    let obstacles = terrain.obstacles();
    let got = obstacles.resolve_at(flat(from), flat(to), BODY_RADIUS, Span::on_foot(from.y));
    if got.deflected {
        return None;
    }
    let to = Vec3f {
        x: got.x,
        y: from.y,
        z: got.z,
    };
    let footed = terrain.footing(from, to);
    if !footed.y.is_finite() || !((footed.y - from.y).abs() <= LEVEL_M) {
        return None;
    }
    if !terrain.foot_step_ok(from, to) {
        return None;
    }
    // Up under something its head would meet (`Feet::step_to` refuses the
    // same step). Whether the body has room where it stands, below, allows a
    // hair of overlap that this does not: beside the edge of a low slab, on
    // ground that rises a finger's width, the feet took a step out from
    // under it and would not take it back (the ring soak's find,
    // 2026-12-28).
    if terrain.head_meets_underside(from, footed) {
        return None;
    }
    // Water, as `Feet::step_to` asks it: a land creature does not swim.
    let on_a_top = terrain.deck_at(footed.x, footed.z, footed.y).is_some();
    if terrain
        .float_height(to.x, to.z)
        .is_some_and(|float| !(on_a_top && footed.y > float))
    {
        return None;
    }
    obstacles
        .is_free_at(flat(footed), BODY_RADIUS, Span::on_foot(footed.y))
        .then_some(footed)
}

/// The next point of a walk from `at` to `place` round `centre` (where its
/// target stood when the place was chosen), `stride` metres on: round the
/// ring and not across it, coming in or out to the place's distance on the
/// way. Straight at the place for the last stride of it, and from the
/// target's very spot, which has no way round.
fn round_toward(at: Vec3f, place: Vec3f, centre: Vec3f, stride: f32) -> Vec3f {
    /// Nearer the middle than this, a point has no angle to speak of.
    const ON_THE_SPOT: f32 = 0.05;
    let (ax, az) = (at.x - centre.x, at.z - centre.z);
    let (px, pz) = (place.x - centre.x, place.z - centre.z);
    let (out, ring) = (ax.hypot(az), px.hypot(pz));
    if out < ON_THE_SPOT || ring < ON_THE_SPOT || at.xz_distance_to(place) <= stride {
        return at.step_toward(place, stride);
    }
    let here = az.atan2(ax);
    let round = turn(pz.atan2(px), here);
    // The way there: round by the wider of the two rings, and in or out.
    let way = (round.abs() * out.max(ring)).hypot(ring - out);
    if !(way > stride) {
        return at.step_toward(place, stride);
    }
    let share = stride / way;
    let angle = here + round * share;
    let radius = out + (ring - out) * share;
    Vec3f {
        x: centre.x + radius * angle.cos(),
        y: at.y,
        z: centre.z + radius * angle.sin(),
    }
}

/// Whether a creature standing at `place` faces somebody at `target_at`: it
/// sees them, and the straight walk at them from there, in strides of
/// `stride`, is one a body takes (`one_way`) until their bodies would touch.
/// From the far side of a wall's end, a fence, a ditch or a shut door it is
/// not. (A body's walk, as the doors stand: an open door is open to it,
/// though the creature's own chase may hold that door to be wall.)
fn faces(
    terrain: &Terrain,
    place: Vec3f,
    target_at: Vec3f,
    stride: f32,
    steps: &mut Steps,
) -> bool {
    /// Nearer than this to touching, the walk is done. (Far from the map's
    /// middle a stride much shorter is one `f32` cannot tell from none.)
    const NEAR_ENOUGH: f32 = 0.001;
    if !terrain.can_see(place, target_at) {
        return false;
    }
    let way = place.xz_distance_to(target_at) - FACES_WITHIN_M;
    let mut at = place;
    // As many strides as the way is long, and one for rounding.
    for _ in 0..(way.max(0.0) / stride).ceil() as usize + 1 {
        let left = at.xz_distance_to(target_at) - FACES_WITHIN_M;
        if !(left > NEAR_ENOUGH) {
            return true;
        }
        let Some(next) = steps.one_way(terrain, at, at.step_toward(target_at, stride.min(left)))
        else {
            return false;
        };
        at = next;
    }
    !(at.xz_distance_to(target_at) - FACES_WITHIN_M > NEAR_ENOUGH)
}

/// The places on the ring of `radius` round `target` where a creature now at
/// `me` would stand clear of every place in `taken`: the nearest round the
/// ring first, and those clear of `crowd` as well before those that are not.
/// None when it is not crowded by any of `taken` (`CROWDED_M`), or when the
/// ring has no room within `FURTHEST_M`.
///
/// Each place in `taken` shuts an arc of the ring; a free place nearest to
/// the creature is at the end of one of those arcs, or straight out from
/// where it stands when it is not on the ring, so those are all that is
/// looked at. `spare` is the angle a creature standing on its target's very
/// spot is taken to be at (it has none of its own).
fn places_round(
    me: P2,
    target: P2,
    radius: f32,
    taken: &[P2],
    crowd: &[P2],
    spare: f32,
) -> Vec<P2> {
    if clear_of(me, taken, CROWDED_M) || !(radius > 0.0) {
        return Vec::new();
    }
    let free = SPACING_M - CLEAR_SLACK;
    let out = me.dist_to(target);
    let here = if out < 0.001 {
        spare
    } else {
        (me.z - target.z).atan2(me.x - target.x)
    };
    let on_ring = |at: f32| P2::new(target.x + radius * at.cos(), target.z + radius * at.sin());
    let mut found: Vec<(bool, f32, f32, P2)> = Vec::new();
    if (out - radius).abs() > OFF_RING_M {
        let place = on_ring(here);
        if clear_of(place, taken, free) {
            found.push((!clear_of(place, crowd, free), 0.0, 0.0, place));
        }
    }
    for (k, t) in taken.iter().enumerate() {
        // One that came to rest on another's very spot shuts the same arc:
        // its ends are weighed once, however many stand there.
        if taken[..k].iter().any(|o| o.dist_to(*t) <= SAME_SPOT_M) {
            continue;
        }
        let d = t.dist_to(target);
        if d < 0.001 {
            // On the target's spot: as near to every place on the ring as to
            // any, so it has no arc ends (and shuts all of a small ring,
            // which `clear_of` below sees).
            continue;
        }
        let cos_half = (radius * radius + d * d - SPACING_M * SPACING_M) / (2.0 * radius * d);
        if !(cos_half > -1.0 && cos_half < 1.0) {
            // Its room does not reach the ring, or covers all of it.
            continue;
        }
        let half = cos_half.acos() + EDGE_ANGLE;
        let mid = (t.z - target.z).atan2(t.x - target.x);
        for at in [mid + half, mid - half] {
            let place = on_ring(at);
            let round = turn(at, here);
            if round.abs() * radius > FURTHEST_M || !clear_of(place, taken, free) {
                continue;
            }
            found.push((!clear_of(place, crowd, free), round.abs(), round, place));
        }
    }
    // The nearest first. Two as near as each other (the two ends of one arc,
    // for a creature standing on the place that shuts it) differ by a
    // rounding, so the way round is weighed to a thousandth of a radian: the
    // two then weigh the same, but for the rare pair a rounding edge falls
    // between, and a tie goes one way always. (Either is as good a place.)
    let weighed = |round: f32| (round * 1000.0).round() as i32;
    found.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(weighed(a.1).cmp(&weighed(b.1)))
            .then(a.2.total_cmp(&b.2))
    });
    // The ends of two arcs may be one place: once.
    let mut places: Vec<P2> = Vec::with_capacity(found.len());
    for (_, _, _, place) in found {
        if places.iter().all(|p| p.dist_to(place) > SAME_SPOT_M) {
            places.push(place);
        }
    }
    places
}

impl Entity {
    /// Whether it is striking at somebody who stands at `target_at`: in its
    /// attack with hit points left (one a damage-over-time tick has just
    /// killed is still in its attack until the kill is played), nobody's
    /// pet, and they within the reach it strikes from (`tick_attack` goes
    /// after them again past it).
    fn strikes(&self, target_at: Vec3f) -> bool {
        self.state == EnemyState::Attack
            && self.hp > 0.0
            && self.owner.is_none()
            && self.pos.distance_to(target_at) <= self.melee_range() * STRIKES_WITHIN
    }

    /// One step of a walk to make room, from `from` to `to`, by a creature
    /// striking at somebody who stands at `target_at`: where it would stand,
    /// or `None` for a step that is not taken. Taken only whole (`one_way`)
    /// and only if the same step back is whole too (it ends where this one
    /// began: a body's footing is the floor under it, whichever way it
    /// came); on the plate; into no doorway (so it never comes to hold a
    /// door open, or to stand in the leaf of one that is wall to its chase;
    /// one that stood in a doorway already may walk on out of it); within
    /// reach of its target or at least no further from them; and to where
    /// it goes on striking while they jump `lift` high
    /// (`strikes_through_a_jump`), if it did where it stood. One that did
    /// not (its chase ended at the very edge of its reach, or below them)
    /// may step where the top of their jump is no further from it. And no
    /// step takes it from within the reach it strikes from, of them on
    /// their feet or at the top of a jump, to beyond it (`no_worse`). Reads
    /// nothing of the creature but its reach, and changes nothing.
    ///
    /// The last is asked of every step and not only of the place: on a
    /// hillside the way round to a good place led below its target, where
    /// each step was within its reach of them on their feet and a hop took
    /// them out of the reach it strikes from. A hop then ended the walk,
    /// drew the creature a pace in and made it the newest at its target
    /// (the review of 2026-12-28).
    fn sidestep(
        &self,
        terrain: &Terrain,
        from: Vec3f,
        to: Vec3f,
        target_at: Vec3f,
        lift: f32,
        steps: &mut Steps,
    ) -> Option<Vec3f> {
        let footed = steps.one_way(terrain, from, to)?;
        steps.one_way(terrain, footed, from)?;
        if !terrain.on_plate(footed.x, footed.z) {
            return None;
        }
        let obstacles = terrain.obstacles();
        if obstacles.in_doorway(flat(footed), footed.y, BODY_RADIUS)
            && !obstacles.in_doorway(flat(from), from.y, BODY_RADIUS)
        {
            return None;
        }
        let strikes_from = self.melee_range() * STRIKES_WITHIN;
        let was = from.distance_to(target_at);
        let is = footed.distance_to(target_at);
        if !(is <= self.melee_range() || no_worse(is, was, strikes_from)) {
            return None;
        }
        // Whether the step keeps to it while they jump `lift` high.
        let through = |lift: f32| {
            let top = top_of_jump(target_at, lift);
            let no_worse_aloft =
                no_worse(footed.distance_to(top), from.distance_to(top), strikes_from);
            self.strikes_through_a_jump(footed, target_at, lift)
                || (no_worse_aloft && !self.strikes_through_a_jump(from, target_at, lift))
        };
        if through(lift) {
            return Some(footed);
        }
        // Counted where their jump is what decided.
        if lift > 0.0 && through(0.0) {
            steps.held.strides += 1;
        }
        None
    }

    /// Where it stands at the end of the walk from where it is to `place`,
    /// round somebody who stands at `target_at` and jumps `lift` high, in
    /// strides of `stride`, when that walk is one it takes to the end
    /// (`round_toward`, `sidestep`, every stride of it); `None` when it is
    /// not, or when `steps` run out.
    fn walks_round(
        &self,
        terrain: &Terrain,
        place: Vec3f,
        target_at: Vec3f,
        lift: f32,
        stride: f32,
        steps: &mut Steps,
    ) -> Option<Vec3f> {
        let mut at = self.pos;
        // Twice the furthest a place is, and a little: a walk that has not
        // arrived by then is going nowhere.
        let most = (2.0 * FURTHEST_M / stride).ceil() as usize + 8;
        for _ in 0..most {
            let next = round_toward(at, place, target_at, stride);
            at = self.sidestep(terrain, at, next, target_at, lift, steps)?;
            if at.xz_distance_to(place) <= ARRIVED_M {
                return Some(at);
            }
        }
        None
    }

    /// When it next looks whether it stands on another.
    fn looks_next(&self, now: Instant) -> Instant {
        now + secs(LOOK_EVERY_SECS + (self.id % 8) as f32 * LOOK_APART_SECS)
    }

    /// When it looks again after finding nowhere to go.
    fn looks_again(&self, now: Instant) -> Instant {
        now + secs(NOWHERE_SECS + (self.id % 8) as f32 * NOWHERE_APART_SECS)
    }

    /// Whether a doorway it took up on its way to about where `goal` is lies
    /// ahead of it still, and whether it has lined up on it: `None` with no
    /// such doorway.
    pub(crate) fn doorway_ahead(&self, goal: Vec3f) -> Option<bool> {
        self.through_for(goal).map(|through| through.lined_up)
    }

    /// The rings it weighs places on, round somebody who stands at
    /// `target_at` and is `lift` higher at the top of a jump, in the order it
    /// weighs them: its own (as far from them as it stands), the widest its
    /// reach allows where that is wider (it stands well inside its reach:
    /// they came to it, and there is the most room out there), and a tighter
    /// one (`TIGHT_SHARE`). None at all where the widest would lie inside
    /// `RING_LEAST_M`.
    ///
    /// The widest is `RING_SHARE` of its reach on the flat at their height
    /// apart, and no wider than the ring from which they are within the
    /// reach it strikes from at the top of a jump (`strikes_through_a_jump`).
    /// Level with them that second bound changes nothing; below them it is
    /// the one that binds.
    pub(crate) fn rings(&self, target_at: Vec3f, lift: f32) -> [Option<f32>; 3] {
        let on_the_flat = |reach: f32, apart: f32| (reach * reach - apart * apart).max(0.0).sqrt();
        let reach = self.melee_range();
        let apart = target_at.y - self.pos.y;
        let aloft = apart.abs().max((apart + lift).abs());
        let most = (on_the_flat(reach, apart) * RING_SHARE).min(on_the_flat(
            reach * STRIKES_WITHIN - ALOFT_RING_SLACK_M,
            aloft,
        ));
        if !(most >= RING_LEAST_M) {
            return [None; 3];
        }
        let own = self.pos.xz_distance_to(target_at).clamp(RING_LEAST_M, most);
        let tight = (own * TIGHT_SHARE).max(RING_LEAST_M);
        [
            Some(own),
            (most - own >= TIGHT_LEAST_M).then_some(most),
            (own - tight >= TIGHT_LEAST_M).then_some(tight),
        ]
    }

    /// Whether, standing at `stood`, it goes on striking at somebody who
    /// stands at `target_at` while they jump `lift` high: they are within the
    /// reach it strikes from (less `ALOFT_SLACK_M`) on their feet and at the
    /// top of the jump, and so all the way between.
    fn strikes_through_a_jump(&self, stood: Vec3f, target_at: Vec3f, lift: f32) -> bool {
        let within = self.melee_range() * STRIKES_WITHIN - ALOFT_SLACK_M;
        let top = top_of_jump(target_at, lift);
        stood.distance_to(target_at) <= within && stood.distance_to(top) <= within
    }

    /// The nearest free place round its target (`aim`) that it walks to,
    /// stands in no doorway at, strikes from through a jump of theirs and
    /// faces them from: on its own ring first, then the widest, then a
    /// tighter one (`rings`). `taken` are the places it gives way to and
    /// `crowd` the others'.
    ///
    /// Whether it would strike on through a jump is asked of where the walk
    /// to the place ends. Before that walk is taken in its head, a place is
    /// passed over if nowhere a body could stand over it would do, neither
    /// the ground there nor any top (`stands_somewhere`): on a hillside the
    /// places downhill of its target are ones a jump would take it out of,
    /// and asked only where the walk ended, a walk to each of them left the
    /// look no steps for the ring that has the room (the fourth review of
    /// 2026-12-28). All of them, and not the one footing a body finds there
    /// from the height the creature stands at: asked so, a place three
    /// treads up a stair was read at the ground under the stair and passed
    /// over, and one under a deck would have been read at the deck (the
    /// fifth). A top over a place that the creature cannot get onto is
    /// asked like any other, and the walk shows that it cannot: such a
    /// place costs the look its walk (the module's limits).
    fn place_to_go(
        &self,
        terrain: &Terrain,
        aim: Aim,
        taken: &[P2],
        crowd: &[P2],
        stride: f32,
        steps: &mut Steps,
    ) -> Option<Vec3f> {
        let target_at = aim.stands;
        // Its own angle when it stands on its target's very spot: spread by
        // id, so that several there do not all pick one side.
        let spare = (self.id % 1024) as f32 * GOLDEN_ANGLE;
        let obstacles = terrain.obstacles();
        for radius in self.rings(target_at, aim.lift).into_iter().flatten() {
            let places = places_round(flat(self.pos), flat(target_at), radius, taken, crowd, spare);
            for place in places.into_iter().take(PLACES_TRIED) {
                let place = Vec3f {
                    x: place.x,
                    y: self.pos.y,
                    z: place.z,
                };
                // Whether standing at `stood` will do; and, for the count
                // (`Held`), whether it would but for their jump.
                let asked = |stood: Vec3f| {
                    let will_do = self.strikes_through_a_jump(stood, target_at, aim.lift);
                    let but_for_the_jump = !will_do
                        && aim.lift > 0.0
                        && self.strikes_through_a_jump(stood, target_at, 0.0);
                    (will_do, but_for_the_jump)
                };
                let mut but_for_the_jump = false;
                let somewhere = stands_somewhere(terrain, place, |stood| {
                    let (will_do, but) = asked(stood);
                    but_for_the_jump |= but;
                    will_do
                });
                if !somewhere {
                    steps.held.places += usize::from(but_for_the_jump);
                    continue;
                }
                let walk = self.walks_round(terrain, place, target_at, aim.lift, stride, steps);
                let Some(stood) = walk else {
                    continue;
                };
                let (will_do, but_for_the_jump) = asked(stood);
                if !will_do {
                    steps.held.ends += usize::from(but_for_the_jump);
                    continue;
                }
                if !obstacles.in_doorway(flat(stood), stood.y, BODY_RADIUS)
                    && faces(terrain, stood, target_at, stride, steps)
                {
                    return Some(place);
                }
            }
        }
        None
    }

    /// One tick of making room for a creature whose target is at `aim`.
    /// `before` are those it gives way to and `after` the others on that
    /// target, `tick` what the making of room may still do in this tick.
    /// Returns whether it moved.
    ///
    /// On its way to a place it takes the next step, or ends the walk where a
    /// step is not taken. Otherwise, as often as `LOOK_EVERY_SECS`, it looks
    /// whether it stands within `CROWDED_M` of the place of one it gives way
    /// to, and if so picks the nearest free place it can walk to and face its
    /// target from (`place_to_go`); with none, it leaves it for
    /// `NOWHERE_SECS`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn make_room(
        &mut self,
        aim: Aim,
        before: &[Striker],
        after: &[Striker],
        dt: f32,
        now: Instant,
        terrain: &Terrain,
        tick: &mut Tick,
    ) -> bool {
        let step = (self.pace() * PACE_SHARE).min(PACE_MOST) * dt;
        // The ring is round where they stand; whether it strikes at them is
        // asked of where they are, as `tick_attack` asks it.
        let target_at = aim.stands;
        if !self.strikes(aim.at)
            || self.is_rooted()
            || self.is_mezzed()
            || self.is_stunned()
            // Lined up on a doorway it took up on its way to about where
            // they stand (it came within reach before it was through): it
            // stands as it is. Its chase takes the doorway up from there,
            // square to the door, and from a pace aside it would run at the
            // frame. That holds whichever side of the door they are on by
            // now, and whoever it is after: its chase asks no more of the
            // doorway than this does (`through_for`), and it is the chase
            // that would run at the frame. (A doorway it has not lined up on
            // it walks to from wherever it stands; one that was the way to
            // three paces from where they are now, its chase drops.)
            || self.doorway_ahead(target_at) == Some(true)
            || !(step >= STEP_LEAST)
        {
            self.spread.going = None;
            return false;
        }
        if let Some(going) = self.spread.going {
            if going.target_at.distance_to(target_at) <= TARGET_SHIFT_M {
                let next = round_toward(self.pos, going.place, going.target_at, step);
                let asked = &mut Steps::of(2);
                let Some(footed) =
                    self.sidestep(terrain, self.pos, next, target_at, aim.lift, asked)
                else {
                    // It took this walk in its head when it chose the place,
                    // so something has changed since. Its target a little
                    // aside (the step is asked of where they stand now, and
                    // from there it may be one a jump would take it out of
                    // its attack by): it looks again soon, for a place round
                    // where they stand now. Anything else (a door, a snare,
                    // a stride that saw less than its steps do): as one
                    // hemmed in, or it would set off for the same place
                    // again.
                    let moved = going.target_at.distance_to(target_at) > TARGET_STILL_M;
                    tick.held.steps += asked.held.strides;
                    self.spread.going = None;
                    self.spread.look_at = Some(if moved {
                        self.looks_next(now)
                    } else {
                        self.looks_again(now)
                    });
                    return false;
                };
                self.pos = footed;
                // What it last saw of its own walk to its target, it saw from
                // where it stood.
                self.look = None;
                self.face_toward(target_at);
                if footed.xz_distance_to(going.place) <= ARRIVED_M {
                    self.spread.going = None;
                    self.spread.look_at = Some(self.looks_next(now));
                }
                return true;
            }
            self.spread.going = None;
        }
        if self.spread.look_at.is_some_and(|at| now < at) {
            return false;
        }
        if before.len() > BEFORE_MOST {
            // So many were there first that no place is left for it, and
            // weighing theirs against one another is what a look costs.
            self.spread.look_at = Some(self.looks_again(now));
            return false;
        }
        let me = flat(self.pos);
        if before
            .iter()
            .all(|s| !(me.dist_to(flat(s.place)) < CROWDED_M))
        {
            self.spread.look_at = Some(self.looks_next(now));
            return false;
        }
        if tick.looks == 0 || tick.steps < LOOK_STEPS_MOST {
            // This tick has looked enough: in a later one.
            return false;
        }
        tick.looks -= 1;
        self.spread.look_at = Some(self.looks_next(now));
        let taken: Vec<P2> = before.iter().map(|s| flat(s.place)).collect();
        let crowd: Vec<P2> = after
            .iter()
            .take(BEFORE_MOST)
            .map(|s| flat(s.place))
            .collect();
        let mut steps = Steps::of(LOOK_STEPS_MOST);
        let stride = head_stride(step);
        let found = self.place_to_go(terrain, aim, &taken, &crowd, stride, &mut steps);
        tick.steps -= steps.spent;
        tick.held.add(steps.held);
        match found {
            Some(place) => self.spread.going = Some(Going { place, target_at }),
            None => self.spread.look_at = Some(self.looks_again(now)),
        }
        false
    }
}

/// Every creature that is striking makes room for those that were striking at
/// its target before it (`Entity::make_room`). Run once a tick after every
/// creature's own turn, since it reads where all of them stand. `targets` are
/// the tick's targets and where they stand (players and living pets);
/// `crossed` takes each creature that left one AOI cell for another, for the
/// grid and the spawn fan. Returns what it asked (`Asked`).
pub(crate) fn make_room_all(
    enemies: &mut HashMap<EntityId, Entity>,
    targets: &[(EntityId, Vec3f)],
    terrain: &Terrain,
    dt: f32,
    now: Instant,
    crossed: &mut Vec<(EntityId, Cell, Cell)>,
) -> Asked {
    let mut strikers: Vec<Striker> = Vec::new();
    for e in enemies.values_mut() {
        let striking = e
            .target
            .and_then(|target| Some((target, target_pos(targets, target)?)))
            .filter(|(_, target_at)| e.strikes(*target_at));
        match striking {
            Some((target, target_at)) => {
                let since = e.spread.striking_since(target, now);
                strikers.push(Striker {
                    id: e.id,
                    target,
                    target_at,
                    since,
                    place: e.spread.place_or(e.pos),
                });
            }
            None => e.spread.stop(),
        }
    }
    // One target's strikers together, the longest at it first: the map's own
    // order is arbitrary, and the order here is who gives way to whom.
    strikers.sort_by_key(|s| (s.target, s.since, s.id));
    let mut tick = Tick {
        steps: TICK_STEPS_MOST,
        looks: LOOKS_A_TICK_MOST,
        held: Held::default(),
    };
    for ring in strikers.chunk_by_mut(|a, b| a.target == b.target) {
        let Some(first) = ring.first() else {
            continue;
        };
        let aim = Aim {
            at: first.target_at,
            stands: stands_at(terrain, first.target, first.target_at),
            lift: jump_lift(first.target),
        };
        for k in 0..ring.len() {
            let (before, rest) = ring.split_at_mut(k);
            let Some((me, after)) = rest.split_first_mut() else {
                continue;
            };
            let Some(e) = enemies.get_mut(&me.id) else {
                continue;
            };
            let old = aoi::cell_for(e.pos.x, e.pos.z);
            if e.make_room(aim, before, after, dt, now, terrain, &mut tick) {
                let new = aoi::cell_for(e.pos.x, e.pos.z);
                if new != old {
                    crossed.push((me.id, old, new));
                }
            }
            me.place = e.spread.place_or(e.pos);
        }
    }
    Asked {
        steps: TICK_STEPS_MOST - tick.steps,
        looks: LOOKS_A_TICK_MOST - tick.looks,
        held: tick.held,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::entity::{ActiveCc, CcKind, HeldCarry, Look, StuckClock, Through, Walk};
    use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK, STEP_UP};
    use crate::world::zones::MobTemplate;
    use std::sync::Arc;
    use std::time::Duration;

    const PLAYER: EntityId = 1;
    const OTHER: EntityId = 2;
    const TICK: Duration = Duration::from_millis(50);
    const DT: f32 = 0.05;
    /// The test mob runs at 2.5 m a second, so it makes room at half that:
    /// this far in a tick.
    const ROOM_STEP: f32 = 0.0625;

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

    /// An open, level plate at height 0.
    fn plate() -> Terrain {
        Terrain::flat(8, 10.0, 0.0)
    }

    fn plate_with(prisms: &[Prism]) -> Terrain {
        plate().with_obstacles(Arc::new(Obstacles::from_prisms(prisms).unwrap()))
    }

    /// Ground that is `profile` from west to east (a height every 2 m from
    /// x = -10) and the same all the way from south to north.
    fn ground(profile: [f32; 11]) -> Terrain {
        let mut heights = Vec::with_capacity(11 * 11);
        for _ in 0..11 {
            heights.extend_from_slice(&profile);
        }
        Terrain::from_heights(10, 2.0, [0.0; 3], -50.0, heights).unwrap()
    }

    fn at(x: f32, z: f32) -> Vec3f {
        Vec3f { x, y: 0.0, z }
    }

    fn on(t: &Terrain, x: f32, z: f32) -> Vec3f {
        Vec3f {
            x,
            y: t.ground(x, z),
            z,
        }
    }

    /// A mob striking at `target` from `pos`, since `since`.
    fn striker_at(pos: Vec3f, since: Instant, target: EntityId) -> Entity {
        let mut e = Entity::from_spawn(0, pos, template(), since);
        e.threat.insert(target, 10.0);
        e.target = Some(target);
        e.transition(EnemyState::Attack, since);
        e.spread.since = Some((target, since));
        e
    }

    /// A mob striking at the player from `pos`, since `since`.
    fn striker(pos: Vec3f, since: Instant) -> Entity {
        striker_at(pos, since, PLAYER)
    }

    fn ring(mobs: Vec<Entity>) -> HashMap<EntityId, Entity> {
        mobs.into_iter().map(|e| (e.id, e)).collect()
    }

    /// The very same spot (`Vec3f` is not compared with `==` anywhere).
    fn same(a: Vec3f, b: Vec3f) -> bool {
        a.x == b.x && a.y == b.y && a.z == b.z
    }

    fn ids(mobs: &HashMap<EntityId, Entity>) -> Vec<EntityId> {
        let mut ids: Vec<EntityId> = mobs.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// One step of making room, asked of a mob by hand, round somebody who
    /// does not jump.
    fn takes(e: &Entity, t: &Terrain, from: Vec3f, to: Vec3f, target: Vec3f) -> Option<Vec3f> {
        e.sidestep(t, from, to, target, 0.0, &mut Steps::of(8))
    }

    /// What a fight came to.
    #[derive(Default)]
    struct Fought {
        /// The swings each mob took.
        swings: HashMap<EntityId, u32>,
        /// The last tick in which the making of room moved anybody.
        last_move: Option<u32>,
        /// The walks each mob set off on.
        walks: HashMap<EntityId, u32>,
        /// The nearest (on the flat) a step of making room came to the player.
        nearest: f32,
        /// The longest step of making room.
        longest: f32,
        /// What the looks asked of the walking rule, in all and in one tick.
        asked: usize,
        asked_most: usize,
        /// The most that looked for a place in one tick.
        looks_most: usize,
        /// What a jump of the player's decided.
        held: Held,
    }

    /// One tick of the making of room for `mobs`, and what it did, into
    /// `fought`. A mob it moved was striking and is no further from its
    /// target than its reach, or than it was.
    fn make_room_tick(
        mobs: &mut HashMap<EntityId, Entity>,
        targets: &[(EntityId, Vec3f)],
        t: &Terrain,
        now: Instant,
        tick: u32,
        fought: &mut Fought,
    ) {
        let before: HashMap<EntityId, (Vec3f, EnemyState, Option<Vec3f>)> = mobs
            .iter()
            .map(|(id, e)| (*id, (e.pos, e.state, e.spread.going_to())))
            .collect();
        let asked = make_room_all(mobs, targets, t, DT, now, &mut Vec::new());
        assert!(
            asked.steps <= TICK_STEPS_MOST && asked.looks <= LOOKS_A_TICK_MOST,
            "tick {tick}: {asked:?} is more than a tick may ask"
        );
        assert!(
            asked.steps <= asked.looks * LOOK_STEPS_MOST,
            "tick {tick}: {asked:?}: a look asked more than a look may"
        );
        fought.asked += asked.steps;
        fought.asked_most = fought.asked_most.max(asked.steps);
        fought.looks_most = fought.looks_most.max(asked.looks);
        fought.held.add(asked.held);
        for (id, e) in mobs.iter() {
            let (was, state, going) = before[id];
            assert_eq!(e.state, state, "tick {tick}: making room changed a state");
            // A walk it was not on before this tick: a place where it had
            // none, or another place than the one it was going to.
            let set_off = e
                .spread
                .going_to()
                .is_some_and(|to| going.is_none_or(|old| !same(old, to)));
            if set_off {
                *fought.walks.entry(*id).or_default() += 1;
            }
            if same(e.pos, was) {
                continue;
            }
            fought.last_move = Some(tick);
            assert_eq!(
                state,
                EnemyState::Attack,
                "tick {tick}: it moved out of a fight"
            );
            let target = e.target.and_then(|id| target_pos(targets, id)).unwrap();
            let (far, far_was) = (e.pos.distance_to(target), was.distance_to(target));
            assert!(
                far <= e.melee_range() + 1e-4 || far <= far_was + 1e-4,
                "tick {tick}: making room took it out of reach, {far_was} to {far}"
            );
            fought.nearest = fought.nearest.min(e.pos.xz_distance_to(target));
            fought.longest = fought.longest.max(was.xz_distance_to(e.pos));
            // The step is one its own feet take, and take back.
            let there = crate::world::entity::feet_step(t, was, e.pos);
            assert!(
                there.is_some_and(|p| (p.y - e.pos.y).abs() < 1e-3),
                "tick {tick}: from {was:?} to {:?} is no step of its feet ({there:?})",
                e.pos
            );
            let back = crate::world::entity::feet_step(t, e.pos, was);
            assert!(
                back.is_some_and(|p| (p.y - was.y).abs() <= 0.02),
                "tick {tick}: from {:?} its feet do not step back to {was:?} ({back:?})",
                e.pos
            );
        }
    }

    /// `ticks` ticks of a fight with a player standing at `player`, as the AI
    /// step plays one: every mob's own turn, then (with `room`) the making of
    /// room.
    fn fight(
        mobs: &mut HashMap<EntityId, Entity>,
        player: Vec3f,
        t: &Terrain,
        start: Instant,
        ticks: u32,
        room: bool,
    ) -> Fought {
        let targets = [(PLAYER, player)];
        let mut fought = Fought {
            nearest: f32::INFINITY,
            ..Fought::default()
        };
        for tick in 1..=ticks {
            let now = start + TICK * tick;
            for id in ids(mobs) {
                let e = mobs.get_mut(&id).unwrap();
                if e.tick_ai(&targets, &[], &[], DT, now, t).hit.is_some() {
                    *fought.swings.entry(id).or_default() += 1;
                }
            }
            if room {
                make_room_tick(mobs, &targets, t, now, tick, &mut fought);
            }
        }
        fought
    }

    fn apart(mobs: &HashMap<EntityId, Entity>) -> f32 {
        let all: Vec<&Entity> = mobs.values().collect();
        let mut least = f32::INFINITY;
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                least = least.min(a.pos.xz_distance_to(b.pos));
            }
        }
        least
    }

    fn origin() -> P2 {
        P2::new(0.0, 0.0)
    }

    // --- The places ---------------------------------------------------------

    #[test]
    fn a_creature_nobody_crowds_has_nowhere_to_go() {
        let me = P2::new(1.7, 0.0);
        assert!(places_round(me, origin(), 1.7, &[P2::new(-1.7, 0.0)], &[], 0.0).is_empty());
        assert!(places_round(me, origin(), 1.7, &[], &[me], 0.0).is_empty());
    }

    /// Two on one spot: the places for the second are the two ends of the arc
    /// the first shuts, each on the ring and a spacing from the first; and
    /// with somebody of the crowd standing on one, the other comes first.
    #[test]
    fn a_crowded_creature_is_offered_the_places_beside_the_one_it_gives_way_to() {
        let me = P2::new(1.7, 0.0);
        let places = places_round(me, origin(), 1.7, &[me], &[], 0.0);
        assert_eq!(places.len(), 2, "{places:?}");
        for p in &places {
            assert!(
                (p.dist_to(origin()) - 1.7).abs() < 1e-4,
                "off the ring: {p:?}"
            );
            let off = p.dist_to(me);
            assert!(
                (SPACING_M..SPACING_M + 0.1).contains(&off),
                "{off} m from the first"
            );
        }
        assert!(places[0].z < 0.0 && places[1].z > 0.0, "{places:?}");
        let crowded = places_round(me, origin(), 1.7, &[me], &[places[0]], 0.0);
        assert!(crowded[0].z > 0.0 && crowded[1].z < 0.0, "{crowded:?}");
    }

    /// A ring with somebody every 0.88 m round it has no room, and one whose
    /// nearest free place is further round than `FURTHEST_M` has none either.
    #[test]
    fn a_full_ring_and_a_long_way_round_offer_nothing() {
        let on_ring = |deg: f32| {
            let a = deg.to_radians();
            P2::new(1.7 * a.cos(), 1.7 * a.sin())
        };
        let full: Vec<P2> = (0..12).map(|k| on_ring(k as f32 * 30.0)).collect();
        assert!(places_round(on_ring(0.0), origin(), 1.7, &full, &[], 0.0).is_empty());
        // A long reach: the free places are 6.6 m round a ring of 3 m.
        let far = |deg: f32| {
            let a = deg.to_radians();
            P2::new(3.0 * a.cos(), 3.0 * a.sin())
        };
        let most: Vec<P2> = (-7..=7).map(|k| far(k as f32 * 16.0)).collect();
        assert!(places_round(far(0.0), origin(), 3.0, &most, &[], 0.0).is_empty());
        assert!(!places_round(far(96.0), origin(), 3.0, &most, &[], 0.0).is_empty());
    }

    /// A creature standing on its target's very spot, with another there too,
    /// is offered the place straight out along its spare angle.
    #[test]
    fn a_creature_on_its_targets_spot_comes_straight_out() {
        let places = places_round(origin(), origin(), RING_LEAST_M, &[origin()], &[], 0.5);
        assert_eq!(places.len(), 1, "{places:?}");
        let p = places[0];
        assert!((p.dist_to(origin()) - RING_LEAST_M).abs() < 1e-4);
        assert!((p.z.atan2(p.x) - 0.5).abs() < 1e-4);
    }

    /// The way to a place is round the target: every stride of it stays on
    /// the ring, is no longer than a stride, and the last one lands on the
    /// place. From the target's very spot it is straight out.
    #[test]
    fn the_way_to_a_place_is_round_the_ring() {
        let centre = at(3.0, -2.0);
        let on_ring = |deg: f32, r: f32| {
            let a = deg.to_radians();
            at(centre.x + r * a.cos(), centre.z + r * a.sin())
        };
        for (from, to) in [(10.0f32, 150.0f32), (10.0, -170.0), (-80.0, 95.0)] {
            let (mut here, place) = (on_ring(from, 1.7), on_ring(to, 1.7));
            let mut strides = 0;
            while here.xz_distance_to(place) > 1e-4 {
                let next = round_toward(here, place, centre, 0.1);
                let stride = here.xz_distance_to(next);
                assert!(
                    stride <= 0.1 + 1e-4 && stride > 0.01,
                    "a stride of {stride}"
                );
                let out = next.xz_distance_to(centre);
                assert!((out - 1.7).abs() < 0.01, "{out} m out, off the ring");
                here = next;
                strides += 1;
                assert!(strides < 80, "it never arrives");
            }
        }
        // In from further out and round at once, never further out than it began.
        let (mut here, place) = (on_ring(0.0, 2.1), on_ring(60.0, 1.2));
        for _ in 0..40 {
            let next = round_toward(here, place, centre, 0.1);
            assert!(next.xz_distance_to(centre) <= here.xz_distance_to(centre) + 1e-4);
            assert!(here.xz_distance_to(next) <= 0.1 + 1e-4);
            here = next;
        }
        assert!(here.xz_distance_to(place) < 1e-4);
        let out = round_toward(centre, on_ring(40.0, 1.05), centre, 0.1);
        assert!((out.xz_distance_to(centre) - 0.1).abs() < 1e-4);
    }

    // --- The walk -----------------------------------------------------------

    /// Three mobs come to rest on one spot. They end a spacing apart, every
    /// one of them within reach and striking; the first of them never moved
    /// and the others made one walk each; they are still long before the
    /// end; and each swung exactly as often as three left standing in one
    /// another would have.
    #[test]
    fn three_that_came_to_rest_on_one_spot_stand_apart_and_strike_on() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let three = || {
            ring(vec![
                striker(spot, start),
                striker(spot, start),
                striker(spot, start),
            ])
        };
        let mut mobs = three();
        let first = ids(&mobs)[0];
        let fought = fight(&mut mobs, at(0.0, 0.0), &t, start, 600, true);
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
        for e in mobs.values() {
            assert_eq!(e.state, EnemyState::Attack);
            assert!(e.pos.distance_to(at(0.0, 0.0)) <= e.melee_range() + 1e-4);
            assert!(!e.spread.is_going());
        }
        assert!(same(mobs[&first].pos, spot), "the first of them gave way");
        assert!(
            fought.last_move.is_some_and(|tick| tick < 200),
            "still making room at tick {:?}",
            fought.last_move
        );
        let mut walks: Vec<u32> = ids(&mobs)
            .iter()
            .map(|id| fought.walks.get(id).copied().unwrap_or(0))
            .collect();
        walks.sort_unstable();
        assert_eq!(walks, vec![0, 1, 1], "each to its own place, once");
        assert!(
            fought.longest <= ROOM_STEP + 1e-4,
            "a step of {}",
            fought.longest
        );
        let mut stacked = three();
        let left = fight(&mut stacked, at(0.0, 0.0), &t, start, 600, false);
        assert_eq!(apart(&stacked), 0.0);
        let counts = |f: &Fought| {
            let mut counts: Vec<u32> = f.swings.values().copied().collect();
            counts.sort_unstable();
            counts
        };
        assert_eq!(counts(&fought), counts(&left));
        assert_eq!(counts(&fought), vec![12, 12, 12]);
    }

    /// Eight on one spot all find a place, and each walks round its target to
    /// it: none comes nearer them than the tightest ring on the way.
    #[test]
    fn a_pile_of_eight_stands_round_and_nobody_walks_through_their_target() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let mut mobs = ring((0..8).map(|_| striker(spot, start)).collect());
        let fought = fight(&mut mobs, at(0.0, 0.0), &t, start, 1_200, true);
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
        for e in mobs.values() {
            assert_eq!(e.state, EnemyState::Attack);
            assert!(e.pos.distance_to(at(0.0, 0.0)) <= e.melee_range() + 1e-4);
        }
        assert!(
            fought.nearest >= RING_LEAST_M - 0.01,
            "one came within {} m of its target on its way",
            fought.nearest
        );
        assert!(
            fought.last_move.is_some_and(|tick| tick < 600),
            "still making room at tick {:?}",
            fought.last_move
        );
    }

    /// Who was striking first keeps its place, whatever its id.
    #[test]
    fn the_one_there_first_keeps_its_place() {
        let t = plate();
        let start = Instant::now();
        let spot = at(0.0, 1.6);
        // The later arrival has the lower id.
        let late = striker(spot, start + Duration::from_secs(1));
        let early = striker(spot, start);
        let (late_id, early_id) = (late.id, early.id);
        assert!(late_id < early_id);
        let mut mobs = ring(vec![late, early]);
        fight(
            &mut mobs,
            at(0.0, 0.0),
            &t,
            start + Duration::from_secs(1),
            200,
            true,
        );
        assert!(same(mobs[&early_id].pos, spot));
        assert!(mobs[&late_id].pos.xz_distance_to(spot) >= SPACING_M - 0.01);
    }

    /// How long it has struck at THIS target is what counts, and the rings of
    /// two targets are nothing to each other. A mob on one player and a mob
    /// on another stand in each other and neither moves. Then the first
    /// turns on the second's player (more hate; it is in reach and stays in
    /// its attack): it is the newcomer there, and it is the one that walks.
    #[test]
    fn who_has_struck_at_this_target_longest_keeps_its_place() {
        let t = plate();
        let start = Instant::now();
        let targets = [(PLAYER, at(0.0, 0.0)), (OTHER, at(3.2, 0.0))];
        let old = striker_at(at(1.6, 0.0), start, PLAYER);
        let settled = striker_at(at(1.5, 0.3), start + Duration::from_secs(5), OTHER);
        let (old_id, settled_id) = (old.id, settled.id);
        let mut mobs = ring(vec![old, settled]);
        let mut fought = Fought::default();
        let later = start + Duration::from_secs(20);
        for tick in 1..=100u32 {
            make_room_tick(
                &mut mobs,
                &targets,
                &t,
                later + TICK * tick,
                tick,
                &mut fought,
            );
        }
        assert_eq!(
            fought.last_move, None,
            "two rings, and one moved for the other"
        );
        // The first turns on the other player.
        let turned = mobs.get_mut(&old_id).unwrap();
        turned.threat.insert(OTHER, 100.0);
        turned.target = Some(OTHER);
        for tick in 101..=400u32 {
            make_room_tick(
                &mut mobs,
                &targets,
                &t,
                later + TICK * tick,
                tick,
                &mut fought,
            );
        }
        assert!(
            same(mobs[&settled_id].pos, at(1.5, 0.3)),
            "the one that was there gave way to the newcomer"
        );
        assert!(mobs[&old_id].pos.xz_distance_to(at(1.5, 0.3)) >= SPACING_M - 0.01);
        assert!(mobs[&old_id].pos.distance_to(at(3.2, 0.0)) <= 1.8 + 1e-4);
    }

    /// In a lane 0.9 m wide the places beside the first mob are in the walls:
    /// the second takes its walk in its head, finds it leads into a wall, and
    /// does not set off. Nobody fidgets at the wall, and it does not look
    /// again every tick: it leaves it a while.
    #[test]
    fn hemmed_in_they_stand_where_they_are() {
        let t = plate_with(&[
            Prism::rect(0.5, 0.45, 6.0, 1.0, 0.0, 3.0),
            Prism::rect(0.5, -1.0, 6.0, -0.45, 0.0, 3.0),
        ]);
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let e = striker(spot, start);
        // Along the lane is a step; one the wall would turn is none.
        assert!(takes(&e, &t, spot, at(1.75, 0.0), at(0.0, 0.0)).is_some());
        assert!(takes(&e, &t, spot, at(1.7, 0.1), at(0.0, 0.0)).is_none());
        let mut mobs = ring(vec![e, striker(spot, start)]);
        let fought = fight(&mut mobs, at(0.0, 0.0), &t, start, 400, true);
        assert_eq!(fought.last_move, None);
        for e in mobs.values() {
            assert!(same(e.pos, spot));
            assert!(!e.spread.is_going());
        }
        // Twenty seconds: a look every three seconds or so, each a few steps
        // into the walls.
        assert!(
            fought.asked > 0 && fought.asked <= 80,
            "{} steps asked of the walking rule",
            fought.asked
        );
    }

    /// The nearest free place stands in a pillar. The walk to it, taken in
    /// its head, ends at the pillar, so the mob does not set off that way at
    /// all: it goes to the place on the other side. And a look costs no more
    /// steps than it is allowed.
    #[test]
    fn a_place_it_cannot_walk_to_is_not_set_off_for() {
        let target = at(0.0, 0.0);
        let spot = at(1.7, 0.0);
        let open = places_round(flat(spot), flat(target), 1.7, &[flat(spot)], &[], 0.0);
        let (near, other) = (open[0], open[1]);
        assert!(near.z < 0.0 && other.z > 0.0);
        let t = plate_with(&[Prism::round(near.x, near.z, 0.15, 8, 0.0, 3.0)]);
        let start = Instant::now();
        let first = striker(spot, start);
        let second = striker(spot, start);
        let id = second.id;
        let to = |p: P2| at(p.x, p.z);
        let mut many = Steps::of(LOOK_STEPS_MOST);
        assert!(second
            .walks_round(&t, to(near), target, 0.0, 0.1, &mut many)
            .is_none());
        let mut few = Steps::of(5);
        assert!(second
            .walks_round(&t, to(other), target, 0.0, 0.1, &mut few)
            .is_none());
        assert_eq!(
            (few.left, few.spent),
            (0, 5),
            "a look out of steps asks no more"
        );
        let mut many = Steps::of(LOOK_STEPS_MOST);
        let stood = second
            .walks_round(&t, to(other), target, 0.0, 0.1, &mut many)
            .expect("the other place is one it walks to");
        assert!(stood.xz_distance_to(to(other)) <= ARRIVED_M);
        let mut mobs = ring(vec![first, second]);
        let targets = [(PLAYER, target)];
        for tick in 1..=300u32 {
            make_room_all(
                &mut mobs,
                &targets,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
            assert!(
                mobs[&id].pos.z >= -1e-4,
                "tick {tick}: it set off for the place in the pillar"
            );
        }
        assert!(mobs[&id].pos.xz_distance_to(to(other)) <= 0.06);
    }

    /// A step up onto a low top under a slab that hangs lower than a body is
    /// tall over that top is not taken; without the slab it is.
    #[test]
    fn a_step_up_under_something_too_low_is_not_taken() {
        let mut low = Prism::rect(2.0, -1.0, 3.0, 1.0, 0.0, 0.25);
        low.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let slab = Prism::rect(2.0, -1.0, 3.0, 1.0, 2.1, 2.4);
        let start = Instant::now();
        let target = at(1.6, 0.9);
        let e = striker(at(1.95, 0.0), start);
        let open = plate_with(std::slice::from_ref(&low));
        let up = takes(&e, &open, at(1.95, 0.0), at(2.05, 0.0), target)
            .expect("the step up onto the low top is one a mob takes");
        assert!((up.y - 0.25).abs() < 1e-4, "{up:?}");
        let under = plate_with(&[low, slab]);
        // Up to the edge it walks under the slab, which is over its head.
        assert!(takes(&e, &under, at(1.5, 0.0), at(1.55, 0.0), target).is_some());
        assert!(takes(&e, &under, at(1.95, 0.0), at(2.05, 0.0), target).is_none());
    }

    /// On a top 2.6 m over the ground, with the player near its corner, the
    /// nearest free place for the third mob is off the edge. No step is taken
    /// off it: all three end on the top, apart.
    #[test]
    fn nobody_makes_room_off_a_ledge() {
        const TOP: f32 = 2.6;
        let mut top = Prism::rect(-2.0, -2.0, 2.0, 2.0, 0.0, TOP);
        top.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = plate_with(&[top]);
        let up = |x: f32, z: f32| Vec3f { x, y: TOP, z };
        let start = Instant::now();
        let (player, spot) = (up(1.8, 1.8), up(1.8, 0.2));
        let e = striker(spot, start);
        assert!(takes(&e, &t, up(1.9, 0.0), up(2.05, 0.0), player).is_none());
        // Nor off a low one, with its target on the ground beside it and
        // well within reach from below: it could not step up again.
        let mut low = Prism::rect(-2.0, -2.0, 2.0, 2.0, 0.0, 0.8);
        low.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let by_low = plate_with(&[low]);
        let from = Vec3f {
            x: 1.9,
            y: 0.8,
            z: 0.0,
        };
        assert!(takes(&e, &by_low, from, at(2.45, 0.0), at(2.6, 0.0)).is_none());
        assert!(takes(&e, &by_low, from, Vec3f { z: 0.1, ..from }, at(2.6, 0.0)).is_some());
        let mut mobs = ring(vec![e, striker(spot, start), striker(spot, start)]);
        fight(&mut mobs, player, &t, start, 600, true);
        for e in mobs.values() {
            assert!((e.pos.y - TOP).abs() < 1e-4, "off the top: {:?}", e.pos);
            assert!(e.pos.x.abs() <= 2.0 && e.pos.z.abs() <= 2.0, "{:?}", e.pos);
        }
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
    }

    /// At the foot of a face (4 m up in 2 m, steeper than a foot climbs), a
    /// step up it is not taken, small as it is; one along its foot is.
    #[test]
    fn nobody_makes_room_up_a_face() {
        let t = ground([0.0, 0.0, 0.0, 0.0, 0.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0]);
        let start = Instant::now();
        let target = on(&t, -2.5, 0.5);
        let foot = on(&t, -2.05, 0.0);
        assert!(foot.y.abs() < 1e-4 && on(&t, -1.95, 0.0).y > 0.05);
        let e = striker(foot, start);
        assert!(takes(&e, &t, foot, on(&t, -1.95, 0.0), target).is_none());
        assert!(takes(&e, &t, foot, on(&t, -2.05, 0.1), target).is_some());
    }

    /// At the lip of a bank that falls away at 62 degrees (a foot goes down
    /// it and does not climb it), a step over the lip is one it can step back
    /// from, and it may take it; the next one down is not, a hand's drop as
    /// it is, and is not taken. So nobody is walked down the bank: with the
    /// player by the lip and the mobs along it, they sort themselves with
    /// nobody further over it than a step.
    #[test]
    fn nobody_makes_room_down_a_bank_it_could_not_climb_back() {
        let fall = 2.0 * 1.913;
        let t = ground([
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            -fall,
            -2.0 * fall,
            -2.0 * fall,
            -2.0 * fall,
            -2.0 * fall,
        ]);
        let start = Instant::now();
        let player = on(&t, -0.7, 0.0);
        let lip = on(&t, -0.05, 1.0);
        let over = on(&t, 0.05, 1.0);
        let down = on(&t, 0.15, 1.0);
        assert!(lip.y.abs() < 1e-4 && (over.y + 0.0957).abs() < 0.01);
        let e = striker(lip, start);
        // Over the lip and back up onto the level is a step each way.
        assert!(one_way(&t, lip, over).is_some() && one_way(&t, over, lip).is_some());
        assert!(takes(&e, &t, lip, over, player).is_some());
        // The next is a level one by the hand (0.19 m down), dry, free and
        // nearer its target than its reach: only the way back refuses it.
        assert!(one_way(&t, over, down).is_some());
        assert!(one_way(&t, down, over).is_none());
        assert!(takes(&e, &t, over, down, player).is_none());
        // Along the bank, a step down it from the lip, it may go.
        assert!(takes(&e, &t, over, on(&t, 0.05, 1.1), player).is_some());
        let spot = on(&t, -0.7, 1.7);
        let mut mobs = ring((0..4).map(|_| striker(spot, start)).collect());
        let targets = [(PLAYER, player)];
        for tick in 1..=800u32 {
            make_room_all(
                &mut mobs,
                &targets,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
            for e in mobs.values() {
                // A step of the walk in its head is 0.1 m: 0.19 m down.
                assert!(e.pos.y > -0.2, "tick {tick}: down the bank at {:?}", e.pos);
                // And from where it stands it walks back up to the level.
                let up = one_way(&t, e.pos, on(&t, e.pos.x - 0.1, e.pos.z));
                assert!(
                    e.pos.x <= 0.0 || up.is_some(),
                    "tick {tick}: no way back up from {:?}",
                    e.pos
                );
            }
        }
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart: {:?}",
            apart(&mobs),
            mobs.values().map(|e| e.pos).collect::<Vec<_>>()
        );
    }

    /// On a hillside (45 degrees) the places beside the first mob on its own
    /// ring are up and down the slope from the player, out of reach; the
    /// second finds one on the tighter ring, within it.
    #[test]
    fn on_a_hillside_the_tighter_ring_has_the_room() {
        let t = ground([-10.0, -8.0, -6.0, -4.0, -2.0, 0.0, 2.0, 4.0, 6.0, 8.0, 10.0]);
        let start = Instant::now();
        let player = on(&t, 0.0, 0.0);
        let spot = on(&t, 0.0, 1.7);
        let (first, second) = (striker(spot, start), striker(spot, start));
        let id = second.id;
        // The place beside the first on its own ring is not one it walks to.
        let wide = places_round(flat(spot), flat(player), 1.7, &[flat(spot)], &[], 0.0);
        assert_eq!(wide.len(), 2);
        for p in wide {
            let place = Vec3f {
                y: spot.y,
                ..at(p.x, p.z)
            };
            assert!(second
                .walks_round(&t, place, player, 0.0, 0.1, &mut Steps::of(LOOK_STEPS_MOST))
                .is_none());
        }
        let mut mobs = ring(vec![first, second]);
        fight(&mut mobs, player, &t, start, 400, true);
        let e = &mobs[&id];
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
        assert!(e.pos.distance_to(player) <= e.melee_range() + 1e-4);
        assert!(
            e.pos.xz_distance_to(player) < 1.4,
            "{} m out: not on the tighter ring",
            e.pos.xz_distance_to(player)
        );
    }

    /// Beside a lake, with the player wading and the mobs along the shore
    /// from them, the nearest free places are out in swimming depth. No mob
    /// steps into it; they find the places on the shallow side.
    #[test]
    fn nobody_makes_room_into_swimming_depth() {
        // Dry at 10 m in the west, a bank, a bed at 4 m under water at 9 m:
        // swimming depth from about x = -3.7.
        let profile = [10.0, 10.0, 9.5, 8.0, 6.0, 4.0, 4.0, 4.0, 4.0, 12.0, 12.0];
        let waters = crate::world::water::Waters::new(vec![crate::world::water::Water {
            name: "the test lake".into(),
            center: [0.0, 0.0],
            level: 9.0,
            radius: 10.0,
        }])
        .unwrap();
        let t = ground(profile).with_waters(Arc::new(waters));
        let swims = |p: Vec3f| t.float_height(p.x, p.z).is_some_and(|f| p.y <= f + 0.05);
        let start = Instant::now();
        let (player, spot) = (on(&t, -3.9, 0.0), on(&t, -3.9, 1.2));
        assert!(!swims(player) && swims(on(&t, -3.0, 0.9)));
        let mut mobs = ring(vec![
            striker(spot, start),
            striker(spot, start),
            striker(spot, start),
        ]);
        let targets = [(PLAYER, player)];
        for tick in 1..=600u32 {
            let now = start + TICK * tick;
            make_room_all(&mut mobs, &targets, &t, DT, now, &mut Vec::new());
            for e in mobs.values() {
                assert!(
                    !swims(e.pos),
                    "tick {tick}: in swimming depth at {:?}",
                    e.pos
                );
            }
        }
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart: {:?}",
            apart(&mobs),
            mobs.values()
                .map(|e| (e.id, e.pos, e.spread))
                .collect::<Vec<_>>()
        );
    }

    /// No step to make room goes into a doorway, with the door open or shut,
    /// and one beside it is taken.
    #[test]
    fn no_step_to_make_room_goes_into_a_doorway() {
        // A wall along x = 0 to 0.3 with a door 1.1 m wide in it.
        let t = plate_with(&[
            Prism::rect(0.0, -5.0, 0.3, -0.55, 0.0, 3.0),
            Prism::rect(0.0, 0.55, 0.3, 5.0, 0.0, 3.0),
            Prism::door(0.0, -0.55, 0.3, 0.55, 0.0, 2.3),
        ]);
        let start = Instant::now();
        let player = at(-1.3, 0.0);
        let e = striker(at(-0.9, 0.0), start);
        assert!(takes(&e, &t, at(-0.9, 0.0), at(-0.8, 0.0), player).is_some());
        for open in [false, true] {
            assert_eq!(t.obstacles().set_open(0, open), open);
            assert!(
                takes(&e, &t, at(-0.5, 0.0), at(-0.38, 0.0), player).is_none(),
                "the door open: {open}"
            );
        }
    }

    /// Two that came to rest in an open doorway (wide enough for it) do not
    /// stay heaped there: a step that begins in the doorway may go on in it,
    /// so the second walks out of it to a place in the room, and stands in no
    /// doorway there. One that has a doorway to go through yet stands.
    #[test]
    fn out_of_a_doorway_it_may_walk() {
        // A wall along x = 0 to 0.3 with an open door 3 m wide in it.
        let t = plate_with(&[
            Prism::rect(0.0, -6.0, 0.3, -1.5, 0.0, 3.0),
            Prism::rect(0.0, 1.5, 0.3, 6.0, 0.0, 3.0),
            Prism::door(0.0, -1.5, 0.3, 1.5, 0.0, 2.3),
        ]);
        assert!(t.obstacles().set_open(0, true));
        let start = Instant::now();
        let player = at(-1.6, 0.0);
        let spot = at(0.2, 0.0);
        let in_doorway = |p: Vec3f| t.obstacles().in_doorway(flat(p), p.y, BODY_RADIUS);
        assert!(in_doorway(spot));
        let (first, second) = (striker(spot, start), striker(spot, start));
        let (first_id, id) = (first.id, second.id);
        let mut waits = striker(spot, start);
        waits.through = Some((
            Through {
                door: 0,
                mid: P2::new(0.15, 0.0),
                way: (-1.0, 0.0),
                off: 0.65,
                lined_up: true,
            },
            player,
        ));
        let waits_id = waits.id;
        let mut mobs = ring(vec![first, second, waits]);
        fight_still(&mut mobs, player, &t, start, 400);
        assert!(same(mobs[&first_id].pos, spot));
        assert!(
            same(mobs[&waits_id].pos, spot),
            "it left its doorway half way"
        );
        let e = &mobs[&id];
        assert!(!in_doorway(e.pos), "still in the doorway at {:?}", e.pos);
        assert!(e.pos.xz_distance_to(spot) >= SPACING_M - 0.01);
        assert!(e.pos.distance_to(player) <= e.melee_range() + 1e-4);
    }

    /// `ticks` ticks of the making of room alone (no mob's own turn).
    fn fight_still(
        mobs: &mut HashMap<EntityId, Entity>,
        player: Vec3f,
        t: &Terrain,
        start: Instant,
        ticks: u32,
    ) -> Fought {
        let targets = [(PLAYER, player)];
        let mut fought = Fought {
            nearest: f32::INFINITY,
            ..Fought::default()
        };
        for tick in 1..=ticks {
            make_room_tick(mobs, &targets, t, start + TICK * tick, tick, &mut fought);
        }
        fought
    }

    /// The fourth of a pile by the end of a wall would find its place round
    /// the wall's end, out of sight of the player it strikes at. It is not
    /// taken: every one of them ends where it sees them.
    #[test]
    fn a_place_behind_a_walls_end_is_not_taken() {
        let t = plate_with(&[Prism::rect(0.6, -0.1, 6.0, 0.1, 0.0, 3.0)]);
        let start = Instant::now();
        let player = at(1.2, -0.5);
        let spot = at(-0.45, -0.5);
        // The place itself, as the ring has it: walked to, and not faced from.
        let behind = at(0.71, 1.08);
        let e = striker(at(-0.13, 0.48), start);
        let mut steps = Steps::of(LOOK_STEPS_MOST);
        let stood = e
            .walks_round(&t, behind, player, 0.0, 0.1, &mut steps)
            .expect("the walk round the wall's end is one it takes");
        assert!(!faces(&t, stood, player, 0.1, &mut steps));
        assert!(faces(&t, at(-0.13, -1.48), player, 0.1, &mut steps));
        let mut mobs = ring((0..4).map(|_| striker(spot, start)).collect());
        fight_still(&mut mobs, player, &t, start, 800);
        for e in mobs.values() {
            assert!(
                t.can_see(e.pos, player),
                "it stands behind the wall at {:?}",
                e.pos
            );
        }
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
    }

    /// A place is one it faces its target from, which is two things. Past a
    /// screen it does not see through (and walks through), it does not see
    /// them; past a low fence it sees over (and does not walk through), its
    /// feet do not walk at them. Neither is taken: it goes to the place on
    /// the other side of the one it gives way to.
    #[test]
    fn a_place_it_does_not_face_them_from_is_not_taken() {
        let start = Instant::now();
        let (player, spot) = (at(0.0, 0.0), at(1.7, 0.0));
        // Between the nearer place (the first one weighed, at z < 0) and the
        // player, and out of the way of everything else.
        let mut screen = Prism::rect(0.6, -0.7, 0.8, -0.3, 0.0, 3.0);
        screen.flags = FLAG_SIGHT;
        let mut fence = Prism::rect(0.6, -0.7, 0.8, -0.3, 0.0, 0.6);
        fence.flags = FLAG_WALK;
        let open = places_round(flat(spot), flat(player), 1.7, &[flat(spot)], &[], 0.0);
        let near = at(open[0].x, open[0].z);
        assert!(near.z < 0.0);
        for (what, between, sees, walks) in [
            ("a screen", screen, false, true),
            ("a fence", fence, true, false),
        ] {
            let t = plate_with(&[between]);
            assert_eq!(t.can_see(near, player), sees, "{what}");
            let mut feet = near;
            let mut walked = true;
            while walked && feet.xz_distance_to(player) > FACES_WITHIN_M + 0.001 {
                match one_way(&t, feet, feet.step_toward(player, 0.0625)) {
                    Some(next) => feet = next,
                    None => walked = false,
                }
            }
            assert_eq!(walked, walks, "{what}");
            assert!(
                !faces(&t, near, player, 0.0625, &mut Steps::of(64)),
                "{what}"
            );
            let (first, second) = (striker(spot, start), striker(spot, start));
            let id = second.id;
            let mut mobs = ring(vec![first, second]);
            fight_still(&mut mobs, player, &t, start, 300);
            let e = &mobs[&id];
            assert!(
                e.pos.z > 0.5 && e.pos.xz_distance_to(spot) >= SPACING_M - 0.01,
                "{what}: it stands at {:?}",
                e.pos
            );
        }
    }

    /// Far from the map's middle a stride of the last hair of the straight
    /// walk at its target is one `f32` cannot tell from none; a place is
    /// faced there as anywhere.
    #[test]
    fn a_place_is_faced_wherever_on_the_plate_it_is() {
        // A plate as wide as the zone's: 4 km.
        let t = Terrain::flat(400, 10.0, 0.0);
        for (x, z) in [
            (-30.0, 5.0),
            (0.0, 0.0),
            (800.0, -650.0),
            (-1_990.0, 1_200.0),
            (1_900.0, 1_900.0),
        ] {
            for out in [1.7f32, 1.2, 1.05] {
                for stride in [0.0625f32, 0.1, 0.04] {
                    for way in 0..8 {
                        let turn = way as f32 * 0.7;
                        let place = at(x + out * turn.cos(), z + out * turn.sin());
                        let mut steps = Steps::of(64);
                        assert!(
                            faces(&t, place, at(x, z), stride, &mut steps),
                            "from {out} m off ({x}, {z}), {turn} round, in strides of {stride}"
                        );
                        assert!(steps.spent <= 24, "{} steps", steps.spent);
                    }
                }
            }
        }
        // And a heap sorts itself out there as it does in the middle.
        let start = Instant::now();
        let player = at(1_900.0, -1_850.0);
        let spot = at(1_901.2, -1_851.2);
        let mut mobs = ring((0..5).map(|_| striker(spot, start)).collect());
        let fought = fight_still(&mut mobs, player, &t, start, 600);
        assert_eq!(fought.walks.len(), 4, "{:?}", fought.walks);
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
    }

    /// How long it has struck without a break is what counts: one whose
    /// attack was broken off and begun again is the newcomer, however long
    /// ago it first came, and it looks for its place at once, whatever it
    /// had found before.
    #[test]
    fn an_attack_begun_again_is_a_newcomers() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let mut early = striker(spot, start);
        let late = striker(spot, start + Duration::from_secs(1));
        let (early_id, late_id) = (early.id, late.id);
        assert!(early_id < late_id);
        // As after a look that found nowhere to go.
        early.spread.look_at = Some(start + Duration::from_secs(100));
        let now = start + Duration::from_secs(10);
        early.transition(EnemyState::Chase, now);
        early.transition(EnemyState::Attack, now);
        let mut mobs = ring(vec![early, late]);
        let targets = [(PLAYER, at(0.0, 0.0))];
        make_room_all(&mut mobs, &targets, &t, DT, now + TICK, &mut Vec::new());
        assert!(
            mobs[&early_id].spread.is_going(),
            "the newcomer did not look for a place at once"
        );
        assert!(!mobs[&late_id].spread.is_going());
        for tick in 2..=200u32 {
            make_room_all(
                &mut mobs,
                &targets,
                &t,
                DT,
                now + TICK * tick,
                &mut Vec::new(),
            );
        }
        assert!(same(mobs[&late_id].pos, spot));
        assert!(mobs[&early_id].pos.xz_distance_to(spot) >= SPACING_M - 0.01);
    }

    /// A walk a creature sets off on is one it finishes when nothing changes
    /// on the way: it took that very walk in its head, step for step. Held
    /// here where a walk in longer strides sees less than the steps do: along
    /// the lip of a bank it cannot climb, which its ring pokes over by a
    /// hair (one stride over the lip and back is a step each way; two steps
    /// over it are not), for two hundred ways the ring lies to the lip.
    #[test]
    fn a_walk_it_sets_off_on_is_one_it_finishes() {
        let fall = 2.0 * 1.913;
        let t = ground([
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            -fall,
            -2.0 * fall,
            -2.0 * fall,
            -2.0 * fall,
            -2.0 * fall,
        ]);
        let start = Instant::now();
        let (mut over, mut round_about) = (0, 0);
        for k in 0..200 {
            // The ring's far point lies from 4 mm short of the lip to 6 mm
            // over it.
            let poke = -0.004 + k as f32 * 0.000_05;
            let player = on(&t, poke - 1.7, 0.0);
            let on_ring = |deg: f32| {
                let a = deg.to_radians();
                on(&t, player.x + 1.7 * a.cos(), 1.7 * a.sin())
            };
            // Two on one spot, and a third, there before them, on the place
            // beside it: the walk left to the second is across the far point.
            let spot = on_ring(-17.0);
            let beside = places_round(flat(spot), flat(player), 1.7, &[flat(spot)], &[], 0.0)[0];
            let third = striker(on(&t, beside.x, beside.z), start);
            let (first, second) = (striker(spot, start), striker(spot, start));
            let id = second.id;
            let mut mobs = ring(vec![third, first, second]);
            let targets = [(PLAYER, player)];
            let mut place = None;
            for tick in 1..=200u32 {
                let was_going = mobs[&id].spread.is_going();
                make_room_all(
                    &mut mobs,
                    &targets,
                    &t,
                    DT,
                    start + TICK * tick,
                    &mut Vec::new(),
                );
                let e = &mobs[&id];
                if let Some(to) = e.spread.going_to() {
                    place = Some(to);
                } else if was_going {
                    let to = place.expect("it was on its way somewhere");
                    assert!(
                        e.pos.xz_distance_to(to) <= ARRIVED_M,
                        "poke {poke}: the walk for {to:?} was cut short at {:?}",
                        e.pos
                    );
                    break;
                }
            }
            match place {
                Some(to) if to.z > 0.0 => over += 1,
                Some(_) => round_about += 1,
                None => {}
            }
        }
        // Both happened: the walk across the far point where the lip let it,
        // and the long way round where it did not.
        assert!(
            over > 20 && round_about > 20,
            "{over} over, {round_about} round"
        );
    }

    /// With the player by the plate's edge, the places past it are no places:
    /// nobody makes room off the plate.
    #[test]
    fn nobody_makes_room_off_the_plate() {
        let t = plate();
        let start = Instant::now();
        let player = at(39.2, 0.0);
        let e = striker(at(39.9, 1.0), start);
        assert!(takes(&e, &t, at(39.95, 1.0), at(40.05, 1.0), player).is_none());
        assert!(takes(&e, &t, at(39.95, 1.0), at(39.95, 1.1), player).is_some());
        let mut mobs = ring((0..9).map(|_| striker(at(37.5, 0.0), start)).collect());
        let targets = [(PLAYER, player)];
        for tick in 1..=1_200u32 {
            make_room_all(
                &mut mobs,
                &targets,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
            for e in mobs.values() {
                assert!(
                    t.on_plate(e.pos.x, e.pos.z),
                    "tick {tick}: off the plate at {:?}",
                    e.pos
                );
            }
        }
    }

    /// Rooted, stunned or mezzed, a mob makes no room; nor does nobody's pet,
    /// one that cannot move, or one with no hit points left.
    #[test]
    fn a_mob_that_is_held_makes_no_room() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        // Asked of the making of room alone: a pet's own turn is another's.
        // (The one they would give way to is made first: the lowest id.)
        let first = striker(spot, start);
        let mut pet = striker(spot, start);
        pet.owner = Some(77);
        // One that cannot move at all (a dummy, a snare of all its pace) does
        // not set off on a walk that would never end.
        let mut still = striker(spot, start);
        still.mob.speed = 0.0;
        // One a damage-over-time tick has just killed: in its attack until
        // the kill is played, after the making of room.
        let mut dying = striker(spot, start);
        dying.hp = 0.0;
        // One that crawls (a step under `STEP_LEAST`: its walk round the ring
        // would take minutes) does not set off either.
        let mut crawls = striker(spot, start);
        crawls.mob.speed = 0.15;
        let stand = [
            (pet.id, "a pet"),
            (still.id, "one that cannot move"),
            (dying.id, "one with no hit points"),
            (crawls.id, "one that crawls"),
        ];
        let mut mobs = ring(vec![first, pet, still, dying, crawls]);
        let targets = [(PLAYER, at(0.0, 0.0))];
        for tick in 1..=100u32 {
            make_room_all(
                &mut mobs,
                &targets,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
            for (id, what) in stand {
                assert!(!mobs[&id].spread.is_going(), "tick {tick}: {what} set off");
                assert!(same(mobs[&id].pos, spot), "tick {tick}: {what} made room");
            }
        }
        // A slow one that does get there sets off.
        let first = striker(spot, start);
        let mut slow = striker(spot, start);
        slow.mob.speed = 0.25;
        let slow_id = slow.id;
        let mut mobs = ring(vec![first, slow]);
        make_room_all(&mut mobs, &targets, &t, DT, start + TICK, &mut Vec::new());
        assert!(
            mobs[&slow_id].spread.is_going(),
            "a slow one did not set off"
        );
        for kind in [CcKind::Root, CcKind::Stun, CcKind::Mez] {
            let first = striker(spot, start);
            let mut held = striker(spot, start);
            held.active_cc.push(ActiveCc {
                kind,
                remaining: 100.0,
            });
            let held_id = held.id;
            let mut mobs = ring(vec![first, held]);
            fight(&mut mobs, at(0.0, 0.0), &t, start, 200, true);
            assert!(same(mobs[&held_id].pos, spot), "{kind:?}");
        }
    }

    /// A walk is a walk: half its pace, a snare counted, and never a run.
    #[test]
    fn a_step_to_make_room_is_half_its_pace_and_no_run() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let walk = |change: &dyn Fn(&mut Entity)| {
            let first = striker(spot, start);
            let mut second = striker(spot, start);
            change(&mut second);
            let mut mobs = ring(vec![first, second]);
            let fought = fight_still(&mut mobs, at(0.0, 0.0), &t, start, 1_200);
            assert!(apart(&mobs) >= SPACING_M - 0.01);
            fought.longest
        };
        let plain = walk(&|_| {});
        assert!((plain - ROOM_STEP).abs() < 1e-3, "{plain}");
        // Snared to four tenths of its pace: 1 m a second, half of that.
        let snared = walk(&|e| {
            e.active_cc.push(ActiveCc {
                kind: CcKind::Snare { factor_pct: 60 },
                remaining: 1_000.0,
            })
        });
        assert!((snared - 0.025).abs() < 1e-3, "{snared}");
        // One that runs at 8 m a second walks at the most a walk is.
        let fast = walk(&|e| e.mob.speed = 8.0);
        assert!((fast - PACE_MOST * DT).abs() < 1e-3, "{fast}");
    }

    /// The making of room moves a mob and leaves alone everything that judges
    /// whether it can get to its target: the stuck clock, what it used of its
    /// second, what held it, its way along a wall, its door. Only its cached
    /// look at its own walk goes, taken from where it no longer stands.
    #[test]
    fn making_room_leaves_what_holds_a_mob_alone() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let first = striker(spot, start);
        let mut second = striker(spot, start);
        second.stuck = Some(StuckClock {
            since: start,
            goal: Some(PLAYER),
            start_dist: 5.0,
            last_refused: start,
        });
        second.held_carry = Some(HeldCarry {
            aside: start,
            used: 0.4,
            last_refused: Some(start),
        });
        second.held_by_ground = true;
        second.drawn_off = true;
        second.clean_since = Some(start);
        second.cut_off = true;
        second.detour = Some((1.0, 0.0));
        second.held_at_door = Some(7);
        second.came_through = true;
        second.look = Some(Look {
            to: at(0.0, 0.0),
            ends: Walk::There,
            ticks: 0,
            doors: 0,
            pace: 5.0,
        });
        let id = second.id;
        let held = |e: &Entity| {
            format!(
                "{:?}",
                (
                    e.stuck,
                    e.held_carry,
                    e.held_by_ground,
                    e.drawn_off,
                    e.clean_since,
                    e.cut_off,
                    e.detour,
                    e.held_at_door,
                    e.came_through,
                    (
                        e.target,
                        e.state,
                        e.last_attack_at,
                        e.hp,
                        e.state_entered_at
                    ),
                    &e.route,
                )
            )
        };
        let was = held(&second);
        let mut mobs = ring(vec![first, second]);
        let targets = [(PLAYER, at(0.0, 0.0))];
        for tick in 1..=200u32 {
            make_room_all(
                &mut mobs,
                &targets,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
        }
        assert!(mobs[&id].pos.xz_distance_to(spot) >= SPACING_M - 0.01);
        assert_eq!(held(&mobs[&id]), was);
        assert!(mobs[&id].look.is_none());
    }

    /// A mob on its way to a place whose fight ends, or whose target is gone
    /// or has stepped away, is on its way nowhere.
    #[test]
    fn out_of_the_fight_the_walk_is_over() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let going = |targets: &[(EntityId, Vec3f)]| {
            let (first, second) = (striker(spot, start), striker(spot, start));
            let id = second.id;
            let mut mobs = ring(vec![first, second]);
            make_room_all(&mut mobs, targets, &t, DT, start + TICK, &mut Vec::new());
            assert!(mobs[&id].spread.is_going());
            (mobs, id)
        };
        let here = [(PLAYER, at(0.0, 0.0))];
        // Out of its attack.
        let (mut mobs, id) = going(&here);
        mobs.get_mut(&id)
            .unwrap()
            .transition(EnemyState::Chase, start + TICK * 2);
        assert!(!mobs[&id].spread.is_going());
        // Its target gone from the world.
        let (mut mobs, id) = going(&here);
        make_room_all(&mut mobs, &[], &t, DT, start + TICK * 2, &mut Vec::new());
        assert!(!mobs[&id].spread.is_going());
        // Its target a pace aside: the place was on a ring round where they
        // stood. (Aside to the place's own side, so that a step to it would
        // still be within reach.)
        let (mut mobs, id) = going(&here);
        let aside = [(PLAYER, at(0.0, -0.6))];
        let at_before = mobs[&id].pos;
        make_room_all(&mut mobs, &aside, &t, DT, start + TICK * 2, &mut Vec::new());
        assert!(
            same(mobs[&id].pos, at_before),
            "it took a step to the old place"
        );
        // Its target out of the reach it strikes from (its own turn would
        // send it after them): making room is no way to follow anybody.
        let (mut mobs, id) = going(&here);
        let gone = [(PLAYER, at(-2.0, 0.0))];
        for tick in 2..=40u32 {
            make_room_all(
                &mut mobs,
                &gone,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
            assert!(!mobs[&id].spread.is_going(), "tick {tick}");
            assert!(same(mobs[&id].pos, spot), "tick {tick}");
        }
        // Rooted on its way: it stands where it has got to, and counts as
        // standing there.
        let (mut mobs, id) = going(&here);
        for tick in 2..=4u32 {
            make_room_all(
                &mut mobs,
                &here,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
        }
        let got_to = mobs[&id].pos;
        assert!(!same(got_to, spot) && mobs[&id].spread.is_going());
        mobs.get_mut(&id).unwrap().active_cc.push(ActiveCc {
            kind: CcKind::Root,
            remaining: 100.0,
        });
        make_room_all(&mut mobs, &here, &t, DT, start + TICK * 5, &mut Vec::new());
        assert!(!mobs[&id].spread.is_going());
        assert!(same(mobs[&id].pos, got_to));
        assert!(same(mobs[&id].spread.place_or(got_to), got_to));
    }

    /// A walk cut short by its target stepping a little aside (the place is
    /// kept, and the next step to it, still within its reach of them on
    /// their feet, is one a jump of theirs would take it out of its attack
    /// by) is not the walk of one hemmed in: it looks again within the
    /// second and goes to a place round where its target stands now.
    #[test]
    fn a_walk_cut_short_is_looked_at_again_soon() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let (first, second) = (striker(spot, start), striker(spot, start));
        let id = second.id;
        let mut mobs = ring(vec![first, second]);
        let stood = [(PLAYER, at(0.0, 0.0))];
        for tick in 1..=3u32 {
            make_room_all(
                &mut mobs,
                &stood,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
        }
        assert!(mobs[&id].spread.is_going() && mobs[&id].pos.z < 0.0);
        // The player 0.4 m the other way: under `TARGET_SHIFT_M`.
        let aside = [(PLAYER, at(0.0, 0.4))];
        let mut cut_short = None;
        let mut off_again = None;
        for tick in 4..=400u32 {
            let was_going = mobs[&id].spread.is_going();
            let asked = make_room_all(
                &mut mobs,
                &aside,
                &t,
                DT,
                start + TICK * tick,
                &mut Vec::new(),
            );
            let going = mobs[&id].spread.is_going();
            if cut_short.is_none() && was_going && !going {
                cut_short = Some(tick);
                assert!(
                    mobs[&id].pos.xz_distance_to(spot) < CROWDED_M,
                    "it had made its room already"
                );
                assert_eq!(asked.held.steps, 1, "their jump is what ended it");
            } else if cut_short.is_some() && off_again.is_none() && going {
                off_again = Some(tick);
            }
        }
        let (cut_short, off_again) = (
            cut_short.expect("the walk was cut short"),
            off_again.expect("it set off again"),
        );
        assert!(
            off_again - cut_short <= 20,
            "it stood {} ticks before it looked again",
            off_again - cut_short
        );
        assert!(apart(&mobs) >= SPACING_M - 0.01);
        assert!(mobs[&id].pos.distance_to(at(0.0, 0.4)) <= 1.8 + 1e-4);
    }

    /// Six players with eight mobs heaped on each: the looks of one tick ask
    /// no more of the walking rule than a tick may, the rest wait a tick, and
    /// every heap is sorted all the same.
    #[test]
    fn a_tick_asks_no_more_of_the_walking_rule_than_a_tick_may() {
        let t = plate();
        let start = Instant::now();
        let mut targets = Vec::new();
        let mut all = Vec::new();
        for k in 0..6u32 {
            let player = at(-30.0 + 10.0 * k as f32, 5.0);
            let id = 10 + EntityId::from(k);
            targets.push((id, player));
            for _ in 0..8 {
                all.push(striker_at(at(player.x + 1.7, player.z), start, id));
            }
        }
        let mut mobs = ring(all);
        let mut fought = Fought::default();
        for tick in 1..=1_200u32 {
            make_room_tick(
                &mut mobs,
                &targets,
                &t,
                start + TICK * tick,
                tick,
                &mut fought,
            );
        }
        assert!(
            fought.asked_most <= TICK_STEPS_MOST,
            "{} steps asked in one tick",
            fought.asked_most
        );
        assert!(
            fought.asked_most > TICK_STEPS_MOST - LOOK_STEPS_MOST,
            "only {} steps asked in the busiest tick: the bound was not met",
            fought.asked_most
        );
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart: {:?}",
            apart(&mobs),
            mobs.values()
                .map(|e| (e.id, e.target, e.pos, e.spread))
                .collect::<Vec<_>>()
        );
    }

    /// A step to make room that crosses the edge of an AOI cell is told, so
    /// the grid and the players who come to see the mob keep up.
    #[test]
    fn a_step_across_a_cells_edge_is_told() {
        // A plate wide enough to have the edge of an AOI cell on it.
        let t = Terrain::flat(32, 10.0, 0.0);
        assert!(t.on_plate(aoi::CELL_SIZE + 3.0, 3.0));
        let start = Instant::now();
        let edge = aoi::CELL_SIZE;
        let (player, spot) = (at(edge, 0.0), at(edge + 0.3, 1.67));
        let mut mobs = ring(vec![
            striker(spot, start),
            striker(spot, start),
            striker(spot, start),
        ]);
        let targets = [(PLAYER, player)];
        let mut crossed = Vec::new();
        for tick in 1..=400u32 {
            let before: HashMap<EntityId, Vec3f> =
                mobs.iter().map(|(id, e)| (*id, e.pos)).collect();
            let told = crossed.len();
            make_room_all(
                &mut mobs,
                &targets,
                &t,
                DT,
                start + TICK * tick,
                &mut crossed,
            );
            let mut owed = 0;
            for (id, e) in &mobs {
                let (old, new) = (
                    aoi::cell_for(before[id].x, before[id].z),
                    aoi::cell_for(e.pos.x, e.pos.z),
                );
                if old != new {
                    owed += 1;
                    assert!(crossed[told..].contains(&(*id, old, new)));
                }
            }
            assert_eq!(crossed.len() - told, owed);
        }
        assert!(
            !crossed.is_empty(),
            "nobody crossed the edge: {:?}",
            mobs.values().map(|e| e.pos).collect::<Vec<_>>()
        );
    }

    // --- What the second look at all this found -----------------------------

    /// A jump as the server plays one: 7 m a second up, 20 a second squared
    /// down, fourteen ticks off the ground.
    fn hop(tick: u32) -> f32 {
        let s = (tick % 14) as f32 * DT;
        (7.0 * s - 10.0 * s * s).max(0.0)
    }

    /// Where somebody stands is the floor under them while they are in the
    /// air of a jump, on the ground or on a top; not for somebody afloat, or
    /// higher than a jump lifts.
    #[test]
    fn where_somebody_in_the_air_of_a_jump_stands() {
        let mut top = Prism::rect(4.0, -1.0, 6.0, 1.0, 0.0, 0.8);
        top.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = plate_with(&[top]);
        let up = |x: f32, y: f32| Vec3f { x, y, z: 0.0 };
        for (at, stands) in [
            (up(0.0, 0.0), 0.0),
            (up(0.0, 0.6), 0.0),
            (up(0.0, 1.225), 0.0),
            // Falling from a height, or flying: where they are.
            (up(0.0, 1.5), 1.5),
            // On a top, and in the air over it.
            (up(5.0, 0.8), 0.8),
            (up(5.0, 1.9), 0.8),
            (up(5.0, 2.3), 2.3),
        ] {
            let got = stands_at(&t, PLAYER, at);
            assert!(
                (got.y - stands).abs() < 1e-5 && got.x == at.x && got.z == at.z,
                "somebody at {at:?} stands at {got:?}"
            );
        }
        // A pet does not jump: wherever it is, it stands there.
        let pet = protocol::world::PET_ID_BASE + 1;
        assert!(same(stands_at(&t, pet, up(0.0, 0.6)), up(0.0, 0.6)));
        // Across a gap too narrow to stand in, between two crates, somebody
        // stands on the crates: their floor is not the ground under their
        // middle, a jump's height below them.
        let crate_at = |x0: f32| {
            let mut c = Prism::rect(x0, -1.0, x0 + 1.0, 1.0, 0.0, 0.8);
            c.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            c
        };
        let gap = plate_with(&[crate_at(4.0), crate_at(5.5)]);
        assert!(gap.support(5.25, 0.0, 0.8, 0.0).abs() < 1e-5);
        for (y, stands) in [(0.8f32, 0.8f32), (1.4, 0.8), (2.3, 2.3)] {
            let got = stands_at(&gap, PLAYER, up(5.25, y));
            assert!(
                (got.y - stands).abs() < 1e-5,
                "somebody {y} m up over the gap stands at {got:?}"
            );
        }
        // Afloat a little over the bed they float, however near it is.
        let profile = [10.0, 10.0, 9.5, 8.0, 6.0, 4.0, 4.0, 4.0, 4.0, 12.0, 12.0];
        let waters = crate::world::water::Waters::new(vec![crate::world::water::Water {
            name: "the test lake".into(),
            center: [0.0, 0.0],
            level: 9.0,
            radius: 10.0,
        }])
        .unwrap();
        let lake = ground(profile).with_waters(Arc::new(waters));
        let float = lake.float_height(-3.0, 0.0).expect("swimming depth");
        let bed = lake.ground(-3.0, 0.0);
        assert!(float > bed && float - bed < HOP_M, "{float} over {bed}");
        let afloat = Vec3f {
            x: -3.0,
            y: float,
            z: 0.0,
        };
        assert!(same(stands_at(&lake, PLAYER, afloat), afloat));
        // On a top that stands out of that water (a pier, a bridge) they
        // stand on the top, and a jump there is a jump: only somebody with
        // nothing but water under them floats.
        let mut pier = Prism::rect(1.0, -1.0, 3.0, 1.0, 4.0, 9.5);
        pier.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let piered = lake
            .clone()
            .with_obstacles(Arc::new(Obstacles::from_prisms(&[pier]).unwrap()));
        assert!(piered.float_height(2.0, 0.0).is_some_and(|f| f < 9.5));
        for (y, stands) in [
            (9.5f32, 9.5f32),
            (10.3, 9.5),
            (9.5 + HOP_M + 0.2, 9.5 + HOP_M + 0.2),
        ] {
            let got = stands_at(&piered, PLAYER, up(2.0, y));
            assert!(
                (got.y - stands).abs() < 1e-5,
                "somebody at {y} m over the pier stands at {got:?}"
            );
        }
    }

    /// A hop on the spot moves no ring. Three that came to rest on one spot
    /// round somebody who jumps and jumps end where they would have with them
    /// standing, by the same steps, and once they stand apart a hop stirs
    /// nobody. (Round where their target was, every hop ended the walks under
    /// way, and a look taken with them in the air sized the ring wrong.)
    #[test]
    fn a_hop_on_the_spot_moves_no_ring() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let play = |hops: bool| {
            let mut mobs = HashMap::new();
            for k in 0..3 {
                let mut e = striker(spot, start);
                // The same three in both fights: when each looks goes by id.
                e.id = 9_000 + k;
                mobs.insert(e.id, e);
            }
            let (mut walks, mut steps) = (0u32, 0u32);
            for tick in 1..=500u32 {
                let lift = if hops { hop(tick) } else { 0.0 };
                let targets = [(
                    PLAYER,
                    Vec3f {
                        x: 0.0,
                        y: lift,
                        z: 0.0,
                    },
                )];
                let before: HashMap<EntityId, (Vec3f, bool)> = mobs
                    .iter()
                    .map(|(id, e)| (*id, (e.pos, e.spread.is_going())))
                    .collect();
                make_room_all(
                    &mut mobs,
                    &targets,
                    &t,
                    DT,
                    start + TICK * tick,
                    &mut Vec::new(),
                );
                for (id, e) in &mobs {
                    let (was, going) = before[id];
                    walks += u32::from(e.spread.is_going() && !going);
                    steps += u32::from(!same(e.pos, was));
                    assert!(
                        tick <= 300 || same(e.pos, was),
                        "tick {tick}: a ring long at rest stirred (hops: {hops})"
                    );
                }
            }
            let mut ends: Vec<(EntityId, Vec3f)> = mobs.values().map(|e| (e.id, e.pos)).collect();
            ends.sort_by_key(|(id, _)| *id);
            (ends, walks, steps, apart(&mobs))
        };
        let (stood, walks, steps, room) = play(false);
        assert!(
            walks == 2 && room >= SPACING_M - 0.01,
            "{walks} walks, {room} m"
        );
        let (hopped, hop_walks, hop_steps, _) = play(true);
        assert_eq!((hop_walks, hop_steps), (walks, steps));
        for ((id, a), (_, b)) in stood.iter().zip(&hopped) {
            assert!(same(*a, *b), "mob {id} ends at {b:?} for {a:?}");
        }
    }

    /// A fight as the AI step plays one (every mob's own turn, then the
    /// making of room) round somebody who stands at `stands`: `still` ticks
    /// with them on their feet, then `hopping` ticks of one jump after
    /// another. Returns the walks each mob set off on while they stood.
    /// While they jump, no mob leaves its attack, none moves, and none loses
    /// its standing among the others: a hop takes no creature that has its
    /// room out of its attack.
    fn settle_then_hop(
        mobs: &mut HashMap<EntityId, Entity>,
        stands: Vec3f,
        t: &Terrain,
        start: Instant,
        still: u32,
        hopping: u32,
    ) -> HashMap<EntityId, u32> {
        let mut fought = Fought {
            nearest: f32::INFINITY,
            ..Fought::default()
        };
        let mut rest: HashMap<EntityId, (Vec3f, Option<(EntityId, Instant)>)> = HashMap::new();
        for tick in 1..=still + hopping {
            let now = start + TICK * tick;
            let lift = if tick > still { hop(tick - still) } else { 0.0 };
            let targets = [(
                PLAYER,
                Vec3f {
                    y: stands.y + lift,
                    ..stands
                },
            )];
            if tick == still + 1 {
                rest = mobs
                    .iter()
                    .map(|(id, e)| (*id, (e.pos, e.spread.since)))
                    .collect();
            }
            for id in ids(mobs) {
                let e = mobs.get_mut(&id).unwrap();
                e.tick_ai(&targets, &[], &[], DT, now, t);
                assert!(
                    tick <= still || e.state == EnemyState::Attack,
                    "tick {tick}: a hop {lift} m up took mob {id} at {:?} out of its attack",
                    e.pos
                );
            }
            make_room_tick(mobs, &targets, t, now, tick, &mut fought);
            if tick > still {
                for (id, e) in mobs.iter() {
                    let (was, since) = rest[id];
                    assert!(same(e.pos, was), "tick {tick}: a hop moved mob {id}");
                    assert_eq!(e.spread.since, since, "tick {tick}: mob {id} began again");
                }
            }
        }
        fought.walks
    }

    /// A creature makes room only to a place it goes on striking from while
    /// its target jumps. Four stand close round somebody on a low block, a
    /// quarter of a metre above them, and a fifth on one of them: it goes
    /// out to the widest ring, which is the one from which the top of a jump
    /// is still within the reach it strikes from, not the wider one its
    /// reach on the flat would give. Then they jump and jump: nobody leaves
    /// its attack and nobody moves. (From the ring its reach on the flat
    /// gives, every jump took the fifth out of its attack and brought it
    /// half a metre in, to walk out again: a mob moved at will.)
    #[test]
    fn a_hop_takes_none_that_made_its_room_out_of_its_attack() {
        let mut block = Prism::rect(-0.5, -0.5, 0.5, 0.5, 0.0, 0.25);
        block.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = plate_with(&[block]);
        let start = Instant::now();
        let stands = Vec3f {
            x: 0.0,
            y: 0.25,
            z: 0.0,
        };
        let round = |k: u32| {
            let turn = k as f32 * TAU / 4.0;
            at(1.1 * turn.cos(), 1.1 * turn.sin())
        };
        let mut all: Vec<Entity> = (0..4).map(|k| striker(round(k), start)).collect();
        let last = striker(round(0), start);
        let id = last.id;
        all.push(last);
        let mut mobs = ring(all);
        let walks = settle_then_hop(&mut mobs, stands, &t, start, 300, 280);
        assert_eq!(walks.len(), 1, "{walks:?}");
        assert_eq!(walks.get(&id), Some(&1));
        let e = &mobs[&id];
        let out = e.pos.xz_distance_to(stands);
        let top = (stands.y + crate::world::fall::JUMP_LIFT - e.pos.y).hypot(out);
        assert!(
            out > 1.4 && top <= e.melee_range() * STRIKES_WITHIN - ALOFT_SLACK_M,
            "it stands {out} m out, {top} m from the top of their jump"
        );
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
    }

    /// And the place itself is one it strikes from through a jump, not only
    /// the ring: on a hillside the places round the ring downhill of its
    /// target are lower, and further from the top of their jump, than the
    /// creature stood. Two on one spot level with somebody on a slope, the
    /// slope falling to the east and then to the west: whichever way the
    /// nearer place lies, the second goes to the one uphill, and no jump
    /// takes it out of its attack from there.
    #[test]
    fn a_place_downhill_that_a_jump_would_take_it_out_of_is_not_taken() {
        let start = Instant::now();
        let falls_east = [3.0, 2.7, 2.4, 2.1, 1.8, 1.5, 1.2, 0.9, 0.6, 0.3, 0.0];
        let mut falls_west = falls_east;
        falls_west.reverse();
        for profile in [falls_east, falls_west] {
            let t = ground(profile);
            let stands = on(&t, 0.0, 0.0);
            let spot = on(&t, 0.0, 1.7);
            assert!((spot.y - stands.y).abs() < 1e-4, "level with them");
            let first = striker(spot, start);
            let second = striker(spot, start);
            let id = second.id;
            let mut mobs = ring(vec![first, second]);
            let walks = settle_then_hop(&mut mobs, stands, &t, start, 300, 280);
            assert_eq!(walks.get(&id), Some(&1), "{walks:?}");
            let e = &mobs[&id];
            assert!(
                e.pos.y > stands.y + 0.05 && e.pos.xz_distance_to(spot) >= SPACING_M - 0.01,
                "it stands at {:?}, downhill of {stands:?} or where it was",
                e.pos
            );
        }
    }

    /// Only a doorway it has lined up on, on its way through to this target,
    /// holds a creature where it is. One it has yet to walk to is a walk from
    /// wherever it stands; one that led to where its target no longer is, its
    /// chase drops. Neither stops it making room, and its doorway is left as
    /// it was.
    #[test]
    fn only_a_doorway_it_has_lined_up_on_holds_it() {
        let t = plate();
        let start = Instant::now();
        let (player, spot) = (at(0.0, 0.0), at(1.7, 0.0));
        let doorway = |lined_up: bool| Through {
            door: 0,
            mid: P2::new(3.0, 0.0),
            way: (-1.0, 0.0),
            off: 0.65,
            lined_up,
        };
        for (what, through, goal, walks) in [
            ("lined up on it", doorway(true), player, false),
            ("not lined up on it yet", doorway(false), player, true),
            (
                "lined up on one that led to where they no longer are",
                doorway(true),
                at(0.0, 3.5),
                true,
            ),
        ] {
            let first = striker(spot, start);
            let mut second = striker(spot, start);
            second.through = Some((through, goal));
            let id = second.id;
            let mut mobs = ring(vec![first, second]);
            fight_still(&mut mobs, player, &t, start, 300);
            let e = &mobs[&id];
            assert_eq!(
                e.pos.xz_distance_to(spot) >= SPACING_M - 0.01,
                walks,
                "{what}: it stands at {:?}",
                e.pos
            );
            assert!(walks || same(e.pos, spot), "{what}");
            assert!(
                e.through
                    .is_some_and(|(kept, to)| kept == through && same(to, goal)),
                "{what}: its doorway is {:?}",
                e.through
            );
        }
    }

    /// A stair of 0.45 m is one a foot takes, up and down, and is more than
    /// level footing: no step to make room goes up it or down it. One of
    /// 0.25 m it takes both ways.
    #[test]
    fn a_step_onto_other_footing_is_not_taken() {
        let start = Instant::now();
        let target = at(1.6, 0.9);
        let e = striker(at(1.95, 0.0), start);
        for (high, taken) in [(0.45f32, false), (0.25, true)] {
            let mut top = Prism::rect(2.0, -2.0, 4.0, 2.0, 0.0, high);
            top.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            let t = plate_with(&[top]);
            let below = at(1.95, 0.0);
            let above = Vec3f {
                x: 2.05,
                y: high,
                z: 0.0,
            };
            // Its feet take both.
            let up = crate::world::entity::feet_step(&t, below, at(2.05, 0.0));
            assert!(up.is_some_and(|p| (p.y - high).abs() < 1e-4), "{up:?}");
            let down = crate::world::entity::feet_step(&t, above, below);
            assert!(down.is_some_and(|p| p.y.abs() < 1e-4), "{down:?}");
            assert_eq!(
                takes(&e, &t, below, at(2.05, 0.0), target).is_some(),
                taken,
                "up {high} m"
            );
            assert_eq!(
                takes(&e, &t, above, below, target).is_some(),
                taken,
                "down {high} m"
            );
        }
    }

    /// The straight walk at its target that ends with its head in something
    /// (the last stride of it a step up onto a low top, under a slab too low
    /// over that top) is no walk at them: from there it does not face them.
    #[test]
    fn a_walk_at_them_that_ends_under_something_too_low_is_none() {
        let mut low = Prism::rect(2.57, -2.0, 6.0, 2.0, 0.0, 0.25);
        low.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let slab = Prism::rect(2.2, -2.0, 3.0, 2.0, 2.1, 2.4);
        let target = Vec3f {
            x: 3.5,
            y: 0.25,
            z: 0.0,
        };
        let place = at(1.8, 0.0);
        let open = plate_with(std::slice::from_ref(&low));
        assert!(faces(&open, place, target, 0.0625, &mut Steps::of(64)));
        let under = plate_with(&[low, slab]);
        assert!(under.can_see(place, target));
        assert!(!faces(&under, place, target, 0.0625, &mut Steps::of(64)));
    }

    /// A step that rises under something its head would meet is no step,
    /// whether or not the body would have room where it came to stand: a
    /// creature's own feet refuse it (`Feet::step_to`), so it is not one to
    /// take, and a step out from there is not one to take either, since it
    /// could not be taken back. On ground that falls to the east, a slab's
    /// edge a hair into the body's width, its underside two millimetres
    /// under the head of a body a pace uphill: the step uphill along the
    /// slab's edge is none, for the walking rule here and for its feet, and
    /// so is the step downhill out of it for the making of room; with the
    /// slab a hand higher both are steps.
    #[test]
    fn a_step_that_rises_under_something_too_low_is_none() {
        use crate::world::entity::feet_step;
        use crate::world::obstacles::BODY_HEIGHT;
        let falls_east = [3.0, 2.7, 2.4, 2.1, 1.8, 1.5, 1.2, 0.9, 0.6, 0.3, 0.0];
        let bare = ground(falls_east);
        // The body's width reaches a hair past the slab's edge: far less
        // than the overlap that counts as room (`FREE_SLACK`), more than
        // none.
        let z = 1.0 - BODY_RADIUS + 4e-7;
        let (low, high) = (on(&bare, 0.0, z), on(&bare, -ROOM_STEP, z));
        assert!(high.y > low.y + 0.005, "{high:?} is uphill of {low:?}");
        let slab_over = |under: f32| {
            let slab = Prism::rect(-3.0, 1.0, 3.0, 2.0, under, under + 0.3);
            bare.clone()
                .with_obstacles(Arc::new(Obstacles::from_prisms(&[slab]).unwrap()))
        };
        let e = striker(low, Instant::now());
        let target = Vec3f {
            y: low.y,
            ..at(0.5, z - 1.0)
        };
        let flat_to = |to: Vec3f, from: Vec3f| Vec3f { y: from.y, ..to };
        // Clear of their heads: steps both ways, for the rule and the feet.
        let clear = slab_over(high.y + BODY_HEIGHT + 0.1);
        assert!(one_way(&clear, low, flat_to(high, low)).is_some());
        assert!(feet_step(&clear, low, high).is_some());
        assert!(takes(&e, &clear, high, flat_to(low, high), target).is_some());
        // Two millimetres into the head of the one uphill.
        let t = slab_over(high.y + BODY_HEIGHT - 0.002);
        assert!(
            t.obstacles()
                .is_free_at(flat(high), BODY_RADIUS, Span::on_foot(high.y)),
            "the body has room uphill, by the hair that counts as room"
        );
        assert!(feet_step(&t, low, high).is_none(), "its feet take it");
        assert!(one_way(&t, low, flat_to(high, low)).is_none());
        // Downhill out from under it the feet go, and do not come back: so
        // that is no step to make room by.
        assert!(feet_step(&t, high, low).is_some());
        assert!(one_way(&t, high, flat_to(low, high)).is_some());
        assert!(takes(&e, &t, high, flat_to(low, high), target).is_none());
    }

    /// A walk cut short with its target where they stood (something has come
    /// to stand in its way, as a door shuts) is the walk of one hemmed in: it
    /// leaves it `NOWHERE_SECS` before it looks again. Looking again at once,
    /// it would set off for the same place every half second.
    #[test]
    fn a_walk_cut_short_with_its_target_still_is_left_a_while() {
        let open = plate();
        let start = Instant::now();
        let (player, spot) = (at(0.0, 0.0), at(1.7, 0.0));
        let (first, second) = (striker(spot, start), striker(spot, start));
        let id = second.id;
        let mut mobs = ring(vec![first, second]);
        let targets = [(PLAYER, player)];
        let mut tick = 0u32;
        let mut play = |mobs: &mut HashMap<EntityId, Entity>, t: &Terrain| {
            tick += 1;
            make_room_all(mobs, &targets, t, DT, start + TICK * tick, &mut Vec::new());
            tick
        };
        for _ in 0..3 {
            play(&mut mobs, &open);
        }
        let place = mobs[&id].spread.going_to().expect("it set off");
        let shut = plate_with(&[Prism::round(place.x, place.z, 0.15, 8, 0.0, 3.0)]);
        let cut_short = loop {
            let now = play(&mut mobs, &shut);
            assert!(now < 100, "the walk went on into the post");
            if !mobs[&id].spread.is_going() {
                break now;
            }
        };
        assert!(mobs[&id].pos.xz_distance_to(place) > 0.4);
        let off_again = loop {
            let now = play(&mut mobs, &shut);
            assert!(now < cut_short + 120, "it never looked again");
            if mobs[&id].spread.is_going() {
                break now;
            }
        };
        let waited = (off_again - cut_short) as f32 * DT;
        assert!(
            (NOWHERE_SECS..=NOWHERE_SECS + 1.0).contains(&waited),
            "it looked again after {waited} s"
        );
        // For the place on the other side, which it gets to.
        let other = mobs[&id].spread.going_to().expect("a place");
        assert!(other.xz_distance_to(place) > 1.0);
        for _ in 0..100 {
            play(&mut mobs, &shut);
        }
        assert!(mobs[&id].pos.xz_distance_to(other) <= ARRIVED_M);
    }

    /// A tick in which it did not strike is a break, whatever its state. One
    /// whose target was out of the reach it strikes from for a tick, with its
    /// attack never begun again (stunned, it has no turn to begin it in), is
    /// the newcomer when they are back.
    #[test]
    fn a_tick_out_of_reach_is_a_break_with_no_change_of_state() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let pair = || {
            let early = striker(spot, start);
            let mut late = striker(spot, start + Duration::from_secs(1));
            // With a reach that still has them when they step away.
            late.mob.melee_range = Some(3.0);
            let ids = (early.id, late.id);
            (ring(vec![early, late]), ids)
        };
        let here = [(PLAYER, at(0.0, 0.0))];
        let away = [(PLAYER, at(-0.6, 0.0))];
        let now = start + Duration::from_secs(10);
        // With no break, the later one gives way.
        let (mut mobs, (early, late)) = pair();
        make_room_all(&mut mobs, &here, &t, DT, now, &mut Vec::new());
        assert!(mobs[&late].spread.is_going() && !mobs[&early].spread.is_going());
        // With one, the earlier one does.
        let (mut mobs, (early, late)) = pair();
        make_room_all(&mut mobs, &away, &t, DT, now, &mut Vec::new());
        assert!(!mobs[&late].spread.is_going() && !mobs[&early].spread.is_going());
        assert_eq!(mobs[&early].state, EnemyState::Attack);
        make_room_all(&mut mobs, &here, &t, DT, now + TICK, &mut Vec::new());
        assert!(
            mobs[&early].spread.is_going() && !mobs[&late].spread.is_going(),
            "the one whose striking was broken off kept its place"
        );
    }

    /// At another target it has only begun: it looks for its place there at
    /// once, whatever it had found (or not found) round the last one.
    #[test]
    fn at_another_target_it_looks_at_once() {
        let t = plate();
        let start = Instant::now();
        let spot = at(1.7, 0.0);
        let there_first = striker_at(spot, start, OTHER);
        let mut turns = striker_at(spot, start, PLAYER);
        // As after a look round the player that found nowhere to go.
        turns.spread.look_at = Some(start + Duration::from_secs(100));
        let id = turns.id;
        let mut mobs = ring(vec![there_first, turns]);
        let targets = [(PLAYER, at(0.0, 0.0)), (OTHER, at(0.2, 0.3))];
        let now = start + Duration::from_secs(5);
        make_room_all(&mut mobs, &targets, &t, DT, now, &mut Vec::new());
        assert!(!mobs[&id].spread.is_going(), "it had nobody to give way to");
        if let Some(e) = mobs.get_mut(&id) {
            e.threat.insert(OTHER, 100.0);
            e.target = Some(OTHER);
        }
        make_room_all(&mut mobs, &targets, &t, DT, now + TICK, &mut Vec::new());
        assert!(
            mobs[&id].spread.is_going(),
            "it waited out a look it took round somebody else"
        );
    }

    /// One look asks no more of the walking rule than a look may, whatever
    /// the tick has left: with the nearest free place far round a full ring
    /// and shut by a post at the end of the walk to it, the walk to the next
    /// one is cut short, and the creature stands.
    #[test]
    fn a_look_asks_no_more_of_the_walking_rule_than_a_look_may() {
        let start = Instant::now();
        let player = at(0.0, 0.0);
        let round = |turn: f32| at(1.7 * turn.cos(), 1.7 * turn.sin());
        // Seven that were there first, shoulder to shoulder, and the gap
        // behind the player.
        let turns = [0.0f32, 0.65, -0.65, 1.3, -1.3, 1.95, -1.95];
        let taken: Vec<P2> = turns.iter().map(|a| flat(round(*a))).collect();
        let open = places_round(flat(round(0.0)), flat(player), 1.7, &taken, &[], 0.0);
        assert_eq!(open.len(), 2, "{open:?}");
        let t = plate_with(&[Prism::round(open[0].x, open[0].z, 0.15, 8, 0.0, 3.0)]);
        let mut all: Vec<Entity> = turns.iter().map(|a| striker(round(*a), start)).collect();
        // A slow one: its walk is many steps.
        let mut last = striker(round(0.0), start);
        last.mob.speed = 1.7;
        let id = last.id;
        all.push(last);
        let mut mobs = ring(all);
        let targets = [(PLAYER, player)];
        let asked = make_room_all(&mut mobs, &targets, &t, DT, start + TICK, &mut Vec::new());
        assert_eq!(
            asked,
            Asked {
                steps: LOOK_STEPS_MOST,
                looks: 1,
                held: Held::default(),
            }
        );
        assert!(!mobs[&id].spread.is_going());
        // With the post gone the same look finds the nearest place, and has
        // steps to spare.
        let mut mobs: HashMap<EntityId, Entity> = mobs
            .into_values()
            .map(|mut e| {
                e.spread.look_at = None;
                (e.id, e)
            })
            .collect();
        let asked = make_room_all(
            &mut mobs,
            &targets,
            &plate(),
            DT,
            start + TICK * 2,
            &mut Vec::new(),
        );
        assert!(
            asked.looks == 1 && asked.steps < LOOK_STEPS_MOST,
            "{asked:?}"
        );
        assert!(mobs[&id].spread.is_going());
    }

    /// Ten round a full ring of 1.7 m, and `heap` more on the first one's
    /// spot, all striking since `start`: the mobs, and the heap's ids in the
    /// order they came.
    fn a_full_ring_and_a_heap(
        heap: usize,
        start: Instant,
    ) -> (HashMap<EntityId, Entity>, Vec<EntityId>) {
        let round = |k: u32| {
            let turn = k as f32 * TAU / 10.0;
            at(1.7 * turn.cos(), 1.7 * turn.sin())
        };
        let mut all: Vec<Entity> = (0..10).map(|k| striker(round(k), start)).collect();
        let heaped: Vec<EntityId> = (0..heap)
            .map(|_| {
                let e = striker(round(0), start);
                let id = e.id;
                all.push(e);
                id
            })
            .collect();
        assert!(heaped.windows(2).all(|w| w[0] < w[1]), "ids in order");
        (ring(all), heaped)
    }

    /// No more look for a place in one tick than a tick may have, however
    /// many stand in one another. Round a full ring a look finds no place to
    /// weigh and asks no step, so the steps do not bound it: of twenty on one
    /// spot there, six look in each tick, and all of them have by the fourth.
    #[test]
    fn no_more_look_in_a_tick_than_a_tick_may_have() {
        let t = plate();
        let start = Instant::now();
        let (mut mobs, heaped) = a_full_ring_and_a_heap(20, start);
        let spot = mobs[&heaped[0]].pos;
        let mut fought = Fought::default();
        let targets = [(PLAYER, at(0.0, 0.0))];
        let looked = |mobs: &HashMap<EntityId, Entity>| {
            heaped
                .iter()
                .filter(|id| mobs[*id].spread.look_at.is_some())
                .count()
        };
        for tick in 1..=4u32 {
            make_room_tick(
                &mut mobs,
                &targets,
                &t,
                start + TICK * tick,
                tick,
                &mut fought,
            );
            assert_eq!(
                looked(&mobs),
                (LOOKS_A_TICK_MOST * tick as usize).min(heaped.len())
            );
        }
        assert_eq!((fought.looks_most, fought.asked), (LOOKS_A_TICK_MOST, 0));
        assert!(heaped.iter().all(|id| same(mobs[id].pos, spot)));
    }

    /// A creature with more than `BEFORE_MOST` before it at its target does
    /// not look for a place at all: what a look costs in weighing places
    /// against one another grows with the square of the heap. Of sixty on
    /// one spot beside a full ring of ten, those past the first two dozen
    /// leave it for a long while without a look, and in ten seconds no more
    /// look than the ones before them, each every three seconds or so.
    #[test]
    fn past_the_first_few_dozen_none_looks() {
        let t = plate();
        let start = Instant::now();
        let (mut mobs, heaped) = a_full_ring_and_a_heap(60, start);
        let targets = [(PLAYER, at(0.0, 0.0))];
        // Ten on the ring are before all of the heap, so the first of it
        // with more than `BEFORE_MOST` before it is this far down it.
        let near = BEFORE_MOST + 1 - 10;
        let (mut looks, mut most) = (0usize, 0usize);
        for tick in 1..=200u32 {
            let now = start + TICK * tick;
            let asked = make_room_all(&mut mobs, &targets, &t, DT, now, &mut Vec::new());
            looks += asked.looks;
            most = most.max(asked.looks);
            if tick == 1 {
                assert_eq!(asked.looks, LOOKS_A_TICK_MOST);
                for id in &heaped[near..] {
                    let wait = mobs[id].spread.look_at.expect("it leaves it a while");
                    assert!(
                        wait.duration_since(now).as_secs_f32() >= NOWHERE_SECS - 1e-3,
                        "one far down the heap looks again in {:?}",
                        wait.duration_since(now)
                    );
                }
            }
        }
        assert_eq!(most, LOOKS_A_TICK_MOST);
        // Each of those near the front looks once every three seconds and a
        // bit: four times in ten seconds at the most.
        assert!(
            looks >= near && looks <= near * 4,
            "{looks} looks in ten seconds, of {near} that may look"
        );
    }

    /// The rings a creature weighs places on. Level with somebody: its own,
    /// the widest its reach on the flat allows, and a tighter one. Below
    /// somebody who may jump, the widest is the ring from which the top of
    /// their jump is still within the reach it strikes from; far enough
    /// below them there is none. A pet does not jump.
    #[test]
    fn the_rings_it_weighs() {
        let start = Instant::now();
        let lift = crate::world::fall::JUMP_LIFT;
        let up = |y: f32| Vec3f { x: 0.0, y, z: 0.0 };
        let close = |a: Option<f32>, b: f32| a.is_some_and(|a| (a - b).abs() < 2e-3);
        // Level, and 1.3 m out: all three.
        let e = striker(at(1.3, 0.0), start);
        let [own, widest, tight] = e.rings(up(0.0), lift);
        assert!(
            close(own, 1.3) && close(widest, 1.8 * RING_SHARE) && close(tight, RING_LEAST_M),
            "{own:?} {widest:?} {tight:?}"
        );
        // On the widest already: nothing wider, and a tighter one.
        let e = striker(at(1.71, 0.0), start);
        let [own, widest, tight] = e.rings(up(0.0), lift);
        assert!(
            close(own, 1.71) && widest.is_none() && close(tight, 1.71 * TIGHT_SHARE),
            "{own:?} {widest:?} {tight:?}"
        );
        // Somebody a quarter of a metre above it who may jump: the widest is
        // where the top of the jump is `ALOFT_RING_SLACK_M` inside the reach
        // it strikes from, well inside its reach on the flat.
        let e = striker(at(1.1, 0.0), start);
        let [own, widest, _] = e.rings(up(0.25), lift);
        let top = (0.25 + lift).hypot(widest.expect("a ring"));
        assert!(
            close(own, 1.1) && (top - (1.8 * STRIKES_WITHIN - ALOFT_RING_SLACK_M)).abs() < 2e-3,
            "{own:?} {widest:?}: {top} m from the top of their jump"
        );
        // The same height apart with nobody who jumps (a pet): its reach on
        // the flat, as on level ground.
        let [_, widest, _] = e.rings(up(0.25), 0.0);
        let flat_reach = (1.8f32 * 1.8 - 0.25 * 0.25).sqrt() * RING_SHARE;
        assert!(close(widest, flat_reach), "{widest:?}");
        // Somebody half a metre below it: the top of their jump is 0.7 m
        // over it, a little further off than they are on their feet and
        // still well within the reach it strikes from, so its reach on the
        // flat is what binds.
        let [_, widest, _] = e.rings(up(-0.5), lift);
        let flat_reach = (1.8f32 * 1.8 - 0.5 * 0.5).sqrt() * RING_SHARE;
        assert!(close(widest, flat_reach), "{widest:?}");
        // Somebody 0.7 m above it who may jump: no ring at all. A pet there:
        // the rings its reach on the flat gives.
        assert_eq!(e.rings(up(0.7), lift), [None; 3]);
        assert!(e.rings(up(0.7), 0.0)[0].is_some());
        // And it is a player who jumps, by as much as a jump lifts.
        assert_eq!(jump_lift(PLAYER), lift);
        assert_eq!(jump_lift(protocol::world::PET_ID_BASE + 1), 0.0);
    }

    /// A creature gives way only to those there before it. A place where a
    /// later comer stands is a place for it: it takes the nearest one beside
    /// the creature it gives way to, not the long way round the later comers,
    /// and the one whose place that was makes room in its turn.
    #[test]
    fn a_later_comers_place_is_one_it_takes() {
        let t = plate();
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let (player, spot) = (at(0.0, 0.0), at(1.7, 0.0));
        let first = striker(spot, start);
        let second = striker(spot, start);
        let open = places_round(flat(spot), flat(player), 1.7, &[flat(spot)], &[], 0.0);
        assert_eq!(open.len(), 2, "{open:?}");
        let beside = at(open[0].x, open[0].z);
        // Two that came later stand on the two places beside the first.
        let late: Vec<Entity> = open.iter().map(|p| striker(at(p.x, p.z), later)).collect();
        let (id, on_it) = (second.id, late[0].id);
        let mut all = vec![first, second];
        all.extend(late);
        let mut mobs = ring(all);
        let targets = [(PLAYER, player)];
        make_room_all(&mut mobs, &targets, &t, DT, later + TICK, &mut Vec::new());
        let going = mobs[&id].spread.going_to().expect("it set off");
        assert!(
            going.xz_distance_to(beside) < 0.01,
            "it goes for {going:?}, not the place beside the first at {beside:?}"
        );
        assert!(
            mobs[&on_it].spread.is_going(),
            "the later comer whose place it takes stays on it"
        );
        fight_still(&mut mobs, player, &t, later + TICK, 400);
        assert!(mobs[&id].pos.xz_distance_to(beside) <= ARRIVED_M);
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
    }

    /// Somebody who came up to a creature leaves it well inside its reach, on
    /// a small ring that five fill. The sixth goes out to the widest ring its
    /// reach allows, where there is room, and stands clear of them all.
    #[test]
    fn with_its_own_ring_full_it_goes_out_to_the_widest() {
        let t = plate();
        let start = Instant::now();
        let round = |k: u32| {
            let turn = k as f32 * TAU / 5.0;
            at(1.1 * turn.cos(), 1.1 * turn.sin())
        };
        let mut all: Vec<Entity> = (0..5).map(|k| striker(round(k), start)).collect();
        let last = striker(round(0), start);
        let id = last.id;
        all.push(last);
        let taken: Vec<P2> = (0..5).map(|k| flat(round(k))).collect();
        assert!(places_round(flat(round(0)), origin(), 1.1, &taken, &[], 0.0).is_empty());
        let mut mobs = ring(all);
        let fought = fight_still(&mut mobs, at(0.0, 0.0), &t, start, 300);
        assert_eq!(fought.walks.len(), 1, "{:?}", fought.walks);
        assert_eq!(fought.walks.get(&id), Some(&1));
        let out = mobs[&id].pos.xz_distance_to(at(0.0, 0.0));
        assert!(
            out > 1.6 && out <= 1.8 * RING_SHARE + 1e-3,
            "it stands {out} m from them"
        );
        assert!(
            apart(&mobs) >= SPACING_M - 0.01,
            "they stand {} m apart",
            apart(&mobs)
        );
    }

    // --- What the fourth look at all this found -----------------------------

    /// One step of making room, asked of a mob by hand, round somebody who
    /// jumps.
    fn takes_under(
        e: &Entity,
        t: &Terrain,
        from: Vec3f,
        to: Vec3f,
        target: Vec3f,
    ) -> Option<Vec3f> {
        let lift = crate::world::fall::JUMP_LIFT;
        e.sidestep(t, from, to, target, lift, &mut Steps::of(8))
    }

    /// Every step of a walk is held to the jump, not only the place it ends
    /// on. A creature that goes on striking through a jump where it stands
    /// takes no step to where it would not. One that does not (its chase
    /// ended at the very edge of its reach) steps where the top of the jump
    /// is no further from it, and nowhere else. Round somebody who does not
    /// jump, the same steps are all taken.
    #[test]
    fn a_step_keeps_them_within_a_jump_or_at_least_no_further() {
        let t = plate();
        let e = striker(at(1.7, 0.0), Instant::now());
        let player = at(0.0, 0.0);
        // Level with them a hop is out of the reach it strikes from past
        // 1.78 m, and a step is held 2 cm inside that reach: to 1.755 m.
        let lift = crate::world::fall::JUMP_LIFT;
        let within = e.melee_range() * STRIKES_WITHIN - ALOFT_SLACK_M;
        let edge = (within * within - lift * lift).sqrt();
        assert!((edge - 1.755).abs() < 2e-3, "{edge}");
        let out = |r: f32| at(r, 0.0);
        // Within it, to within it.
        assert!(takes_under(&e, &t, out(1.70), out(1.74), player).is_some());
        // Within it, to past it: not taken, though it is within its reach of
        // them on their feet (and round somebody who does not jump it is).
        assert!(takes_under(&e, &t, out(1.74), out(1.78), player).is_none());
        assert!(takes(&e, &t, out(1.74), out(1.78), player).is_some());
        // Past it already: a step nearer, or round them no further off, yes.
        assert!(takes_under(&e, &t, out(1.79), out(1.76), player).is_some());
        let round = at(1.79 * 0.02f32.cos(), 1.79 * 0.02f32.sin());
        assert!(takes_under(&e, &t, out(1.79), round, player).is_some());
        // Past it, and further still: no.
        assert!(takes_under(&e, &t, out(1.77), out(1.79), player).is_none());
        assert!(takes(&e, &t, out(1.77), out(1.79), player).is_some());
        // And a hair is a hair: from within it, no step ends past it,
        // however short (less than the rounding the other rule allows).
        let (inside, outside) = (out(edge - 4e-5), out(edge + 5e-5));
        assert!(
            e.strikes_through_a_jump(inside, player, lift)
                && !e.strikes_through_a_jump(outside, player, lift)
        );
        assert!(takes_under(&e, &t, inside, outside, player).is_none());
        assert!(takes_under(&e, &t, outside, inside, player).is_some());
        // Nor does a rounding at a time carry one that a hop leaves in its
        // attack to where a hop would take it out: the reach it strikes from
        // is a line no step crosses outward.
        let reach = e.melee_range() * STRIKES_WITHIN;
        let line = (reach * reach - lift * lift).sqrt();
        let top = top_of_jump(player, lift);
        let (near, far) = (out(line - 4e-5), out(line + 5e-5));
        assert!(near.distance_to(top) <= reach && far.distance_to(top) > reach);
        assert!(takes_under(&e, &t, near, far, player).is_none());
        // (One past that line already steps a rounding further.)
        assert!(takes_under(&e, &t, far, out(line + 1.3e-4), player).is_some());
        // The same of them on their feet: somebody 1.3 m below it, whose
        // jump only brings them nearer.
        let below = Vec3f {
            x: 0.0,
            y: -1.3,
            z: 0.0,
        };
        let line = (reach * reach - 1.3 * 1.3).sqrt();
        let (near, far) = (out(line - 3e-5), out(line + 4e-5));
        assert!(near.distance_to(below) <= reach && far.distance_to(below) > reach);
        assert!(takes_under(&e, &t, near, far, below).is_none());
        assert!(takes_under(&e, &t, far, near, below).is_some());
    }

    /// A fight as the AI step plays one round somebody who stands at
    /// `stands` and jumps from the first tick to the last, one jump after
    /// another. No mob leaves its attack and none loses its standing among
    /// the others, on its walk or off it.
    fn hop_all_the_way(
        mobs: &mut HashMap<EntityId, Entity>,
        stands: Vec3f,
        t: &Terrain,
        start: Instant,
        ticks: u32,
    ) -> Fought {
        let mut fought = Fought {
            nearest: f32::INFINITY,
            ..Fought::default()
        };
        let since: HashMap<EntityId, Option<(EntityId, Instant)>> =
            mobs.iter().map(|(id, e)| (*id, e.spread.since)).collect();
        for tick in 1..=ticks {
            let now = start + TICK * tick;
            let lift = hop(tick);
            let targets = [(
                PLAYER,
                Vec3f {
                    y: stands.y + lift,
                    ..stands
                },
            )];
            for id in ids(mobs) {
                let e = mobs.get_mut(&id).unwrap();
                let on_its_walk = e.spread.is_going();
                e.tick_ai(&targets, &[], &[], DT, now, t);
                assert!(
                    e.state == EnemyState::Attack,
                    "tick {tick}: a hop {lift} m up took mob {id} at {:?} out of its attack (on \
                     its walk: {on_its_walk})",
                    e.pos
                );
            }
            make_room_tick(mobs, &targets, t, now, tick, &mut fought);
            for (id, e) in mobs.iter() {
                assert_eq!(
                    e.spread.since, since[id],
                    "tick {tick}: mob {id} began again"
                );
            }
        }
        fought
    }

    /// The way round to a place may lead below its target, and there a hop
    /// takes them out of the reach it strikes from though every step was
    /// within its reach of them on their feet. On a hillside one stands on
    /// another, level with their target. The places uphill are taken, the
    /// near one downhill is one a jump would take it out of, and the one
    /// free place on its ring that is not lies the long way round by the
    /// downhill side. It is not walked to: the creature takes the place on
    /// the tighter ring, and their target jumps the whole time without
    /// taking anybody out of its attack. (It set off the long way round; a
    /// hop while it was at the bottom ended the walk, drew it a pace in and
    /// made it the newest at its target.)
    #[test]
    fn a_walk_that_would_lead_below_them_is_not_set_off_on() {
        // The ground falls a quarter of a metre a metre to the east.
        let t = ground([5.0, 4.5, 4.0, 3.5, 3.0, 2.5, 2.0, 1.5, 1.0, 0.5, 0.0]);
        let start = Instant::now();
        let stands = on(&t, 0.0, 0.0);
        // Round them at 1.7 m: at 0 level with them, a quarter turn on
        // straight uphill of them.
        let round = |deg: f32| {
            let turn = deg.to_radians();
            on(&t, -1.7 * turn.sin(), 1.7 * turn.cos())
        };
        let mut all: Vec<Entity> = [0.0, 40.0, 76.0, 111.0, 150.0]
            .into_iter()
            .map(|deg| striker(round(deg), start))
            .collect();
        let last = striker(round(0.0), start);
        let id = last.id;
        all.push(last);
        let mut mobs = ring(all);
        let fought = hop_all_the_way(&mut mobs, stands, &t, start, 400);
        assert_eq!(fought.walks.len(), 1, "{:?}", fought.walks);
        assert_eq!(fought.walks.get(&id), Some(&1));
        let out = mobs[&id].pos.xz_distance_to(stands);
        assert!(
            (out - 1.7 * TIGHT_SHARE).abs() < 0.02 && apart(&mobs) >= SPACING_M - 0.01,
            "it stands {out} m out, and they {} m apart",
            apart(&mobs)
        );
    }

    /// A walk that goes on after its target has moved a little is asked,
    /// step by step, of where they stand now. Somebody on a low block and
    /// two on one spot below it: the second sets off for the place beside
    /// the first, and they step a third of a metre away from that place.
    /// From where the walk would end, the top of their jump is out of the
    /// reach it strikes from, so the walk stops while it is still within it;
    /// the creature looks again, takes a place round where they stand now,
    /// and no jump takes it out of its attack. (It walked on to the place it
    /// had chosen, and the first hop from there drew it half a metre in.)
    #[test]
    fn a_walk_goes_no_further_than_a_jump_allows_from_where_they_stand_now() {
        let mut block = Prism::rect(-0.5, -0.5, 0.5, 0.8, 0.0, 0.25);
        block.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = plate_with(&[block]);
        let start = Instant::now();
        let lift = crate::world::fall::JUMP_LIFT;
        let stood = Vec3f {
            x: 0.0,
            y: 0.25,
            z: 0.0,
        };
        let first = striker(at(1.5, 0.0), start);
        let second = striker(at(1.5, 0.0), start);
        let id = second.id;
        let mut mobs = ring(vec![first, second]);
        // Until the second has set off.
        let mut fought = Fought {
            nearest: f32::INFINITY,
            ..Fought::default()
        };
        let mut tick = 0;
        while !mobs[&id].spread.is_going() {
            tick += 1;
            assert!(tick < 40, "it never set off");
            let now = start + TICK * tick;
            let targets = [(PLAYER, stood)];
            for mob in ids(&mobs) {
                let e = mobs.get_mut(&mob).unwrap();
                e.tick_ai(&targets, &[], &[], DT, now, &t);
            }
            make_room_tick(&mut mobs, &targets, &t, now, tick, &mut fought);
        }
        // They step along the block, away from the place it is going to.
        let place = mobs[&id].spread.going_to().unwrap();
        let stands = Vec3f { z: 0.3, ..stood };
        let reach = mobs[&id].melee_range() * STRIKES_WITHIN;
        assert!(
            place.z < 0.0
                && place.distance_to(stands) <= mobs[&id].melee_range()
                && place.distance_to(top_of_jump(stands, lift)) > reach,
            "{place:?}"
        );
        let walks = settle_then_hop(&mut mobs, stands, &t, start + TICK * tick, 300, 280);
        assert_eq!(walks.get(&id), Some(&1), "{walks:?}");
        let e = &mobs[&id];
        assert!(
            e.strikes_through_a_jump(e.pos, stands, lift) && apart(&mobs) >= SPACING_M - 0.01,
            "it stands at {:?}, and they {} m apart",
            e.pos,
            apart(&mobs)
        );
    }

    /// A place a jump would take it out of costs the look nothing: it is
    /// refused before the walk to it is taken in its head. Two on one spot
    /// level with somebody on a hillside, the slope falling to the east and
    /// then to the west. Where the nearer place is the one downhill, the
    /// look asks no more of the walking rule than where it is the one uphill
    /// and is taken at once.
    #[test]
    fn a_place_a_jump_would_take_it_out_of_costs_the_look_nothing() {
        let start = Instant::now();
        let falls_east = [3.0, 2.7, 2.4, 2.1, 1.8, 1.5, 1.2, 0.9, 0.6, 0.3, 0.0];
        let mut falls_west = falls_east;
        falls_west.reverse();
        let look = |profile: [f32; 11]| {
            let t = ground(profile);
            let stands = on(&t, 0.0, 0.0);
            let spot = on(&t, 0.0, 1.7);
            let first = striker(spot, start);
            let second = striker(spot, start);
            let id = second.id;
            let mut mobs = ring(vec![first, second]);
            let targets = [(PLAYER, stands)];
            let asked = make_room_all(&mut mobs, &targets, &t, DT, start + TICK, &mut Vec::new());
            let place = mobs[&id].spread.going_to().expect("it set off");
            (asked, t.ground(place.x, place.z) - stands.y)
        };
        let (east, east_up) = look(falls_east);
        let (west, west_up) = look(falls_west);
        assert!(
            east_up > 0.05 && west_up > 0.05,
            "uphill both times: {east_up} m and {west_up} m"
        );
        assert!(
            east.looks == 1
                && east.steps > 0
                && (east.steps, east.looks) == (west.steps, west.looks),
            "{east:?} with the nearer place downhill, {west:?} with it uphill"
        );
        let passed_over = Held {
            places: 1,
            ..Held::default()
        };
        assert!(
            east.held == passed_over && west.held == Held::default(),
            "{east:?} with the nearer place downhill, {west:?} with it uphill"
        );
    }

    /// A look weighs no more than `BEFORE_MOST` of those that came after it.
    /// One stands on another; as many as that came later and stand in a heap
    /// on the far side, and one that came later still stands on the nearer
    /// of the two places beside the first. It is past the ones the look
    /// weighs, so the place is taken as if nobody stood there (and the one
    /// on it makes room in its turn).
    #[test]
    fn a_look_weighs_only_the_first_few_dozen_that_came_after_it() {
        let t = plate();
        let start = Instant::now();
        let (player, spot) = (at(0.0, 0.0), at(1.7, 0.0));
        let first = striker(spot, start);
        let second = striker(spot, start);
        let id = second.id;
        let open = places_round(flat(spot), flat(player), 1.7, &[flat(spot)], &[], 0.0);
        assert_eq!(open.len(), 2, "{open:?}");
        let nearer = at(open[0].x, open[0].z);
        let mut all = vec![first, second];
        all.extend((0..BEFORE_MOST).map(|_| striker(at(-1.7, 0.0), start)));
        all.push(striker(nearer, start));
        assert!(all.windows(2).all(|w| w[0].id < w[1].id), "ids in order");
        let mut mobs = ring(all);
        let targets = [(PLAYER, player)];
        make_room_all(&mut mobs, &targets, &t, DT, start + TICK, &mut Vec::new());
        let going = mobs[&id].spread.going_to().expect("it set off");
        assert!(
            going.xz_distance_to(nearer) < 0.01,
            "it goes for {going:?}, not the nearer place at {nearer:?}"
        );
    }

    /// A creature whose steps are shorter than the strides it took the walk
    /// by in its head ends where that walk ended: on its place, where it was
    /// asked whether it faces its target and strikes on through a jump, and
    /// not a step of its own short of it. A slow one twelve steps and half a
    /// centimetre from its place takes the thirteenth.
    #[test]
    fn a_slow_creature_ends_on_its_place_and_not_a_step_short() {
        let t = plate();
        let start = Instant::now();
        let first = striker(at(1.7, 0.0), start);
        let slow = MobTemplate {
            speed: 1.5,
            ..template()
        };
        let step = slow.speed * PACE_SHARE * DT;
        assert!(step < HEAD_STRIDE_M, "{step}");
        // Its place is where the first one's room ends on the ring, as
        // `places_round` has it. It stands twelve steps and 5 mm short.
        let half = (1.0 - SPACING_M * SPACING_M / (2.0 * 1.7 * 1.7)).acos() + EDGE_ANGLE;
        let turn = half - (12.0 * step + 0.005) / 1.7;
        let spot = at(1.7 * turn.cos(), 1.7 * turn.sin());
        let mut second = Entity::from_spawn(0, spot, slow, start);
        second.threat.insert(PLAYER, 10.0);
        second.target = Some(PLAYER);
        second.transition(EnemyState::Attack, start);
        second.spread.since = Some((PLAYER, start));
        let id = second.id;
        let mut mobs = ring(vec![first, second]);
        let targets = [(PLAYER, at(0.0, 0.0))];
        let mut fought = Fought {
            nearest: f32::INFINITY,
            ..Fought::default()
        };
        let (mut place, mut steps) = (None, 0u32);
        for tick in 1..=60u32 {
            let was = mobs[&id].pos;
            make_room_tick(
                &mut mobs,
                &targets,
                &t,
                start + TICK * tick,
                tick,
                &mut fought,
            );
            steps += u32::from(!same(mobs[&id].pos, was));
            place = mobs[&id].spread.going_to().or(place);
        }
        let place = place.expect("it set off");
        let e = &mobs[&id];
        let short = e.pos.xz_distance_to(place);
        assert!(
            !e.spread.is_going() && steps == 13 && short < 0.002,
            "after {steps} steps it stands {short} m short of its place"
        );
    }

    // --- What the fifth look at all this found ------------------------------

    /// Before a walk is taken in its head, a place is asked of everywhere a
    /// body could stand over it: the ground, and each top there, however
    /// many are stacked. A top under the ground is no footing. (With more
    /// tops over one spot than it asks, eight, the place is not passed
    /// over.)
    #[test]
    fn a_place_is_asked_of_every_footing_over_it() {
        let slab = |x: f32, base: f32, top: f32| {
            let mut p = Prism::rect(x - 0.5, -0.5, x + 0.5, 0.5, base, top);
            p.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            p
        };
        // Two tops over one spot, a buried one over another, and a tall
        // stack of thin ones over a third.
        let mut prisms = vec![
            slab(0.0, 0.0, 0.4),
            slab(0.0, 1.3, 1.5),
            slab(3.0, -2.0, -0.1),
        ];
        prisms.extend((0..9).map(|k| slab(6.0, k as f32 * 0.3, k as f32 * 0.3 + 0.2)));
        prisms.extend((0..8).map(|k| slab(9.0, k as f32 * 0.3, k as f32 * 0.3 + 0.2)));
        let t = plate_with(&prisms);
        let near = |y: f32| move |stood: Vec3f| (stood.y - y).abs() < 1e-3;
        for y in [0.0, 0.4, 1.5] {
            assert!(stands_somewhere(&t, at(0.0, 0.0), near(y)), "at {y}");
        }
        assert!(!stands_somewhere(&t, at(0.0, 0.0), near(1.3)));
        assert!(!stands_somewhere(&t, at(0.0, 0.0), |_| false));
        // Beside the stack, only the ground.
        assert!(stands_somewhere(&t, at(1.0, 0.0), near(0.0)));
        assert!(!stands_somewhere(&t, at(1.0, 0.0), near(0.4)));
        // The buried top holds nobody up.
        assert!(stands_somewhere(&t, at(3.0, 0.0), near(0.0)));
        assert!(!stands_somewhere(&t, at(3.0, 0.0), near(-0.1)));
        // Nine tops: more than it asks, so it does not say no. Eight it
        // asks, every one, and the ground.
        assert!(stands_somewhere(&t, at(6.0, 0.0), |_| false));
        assert!(!stands_somewhere(&t, at(7.0, 0.0), |_| false));
        let mut asked = Vec::new();
        let any = stands_somewhere(&t, at(9.0, 0.0), |stood| {
            asked.push(stood.y);
            false
        });
        assert!(!any && asked.len() == 9, "{any}: {asked:?}");
    }

    /// What is counted as decided by their jump (`Held`) is only that. On
    /// the lip of a steep bank, two on one spot beside their target: one of
    /// the two places is over the bank, out of reach of them on their feet,
    /// jump or no jump. It is passed over, at no cost, and nothing is
    /// counted; whichever side the bank is on.
    #[test]
    fn a_place_out_of_reach_of_them_on_their_feet_is_no_count_of_their_jump() {
        let start = Instant::now();
        let bank_east = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -3.0, -3.0, -3.0, -3.0, -3.0];
        let mut bank_west = bank_east;
        bank_west.reverse();
        let look = |profile: [f32; 11]| {
            let t = ground(profile);
            let stands = on(&t, 0.0, 0.0);
            let spot = on(&t, 0.0, 1.7);
            assert!(stands.y == 0.0 && spot.y == 0.0);
            let open = places_round(flat(spot), flat(stands), 1.7, &[flat(spot)], &[], 0.0);
            assert_eq!(open.len(), 2, "{open:?}");
            let first_over_the_bank = t.ground(open[0].x, open[0].z) < -1.0;
            let first = striker(spot, start);
            let second = striker(spot, start);
            let id = second.id;
            let mut mobs = ring(vec![first, second]);
            let targets = [(PLAYER, stands)];
            let asked = make_room_all(&mut mobs, &targets, &t, DT, start + TICK, &mut Vec::new());
            let place = mobs[&id].spread.going_to().expect("it set off");
            assert!(t.ground(place.x, place.z).abs() < 1e-4, "{place:?}");
            (asked, first_over_the_bank)
        };
        let (east, east_first) = look(bank_east);
        let (west, west_first) = look(bank_west);
        assert!(
            east_first != west_first,
            "one of the two weighs the bank's place first"
        );
        assert!(
            east.held == Held::default() && west.held == Held::default(),
            "{east:?} and {west:?}"
        );
        assert!(
            east.steps > 0 && (east.steps, east.looks) == (west.steps, west.looks),
            "{east:?} and {west:?}"
        );
    }

    /// A step is none where the body would have no room on its new footing,
    /// though nothing turned it on the way: down off a low top to beside a
    /// block that is a step up from the top and a wall from the ground.
    #[test]
    fn a_step_down_to_where_the_body_has_no_room_is_none() {
        let flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let mut ledge = Prism::rect(-3.0, -2.0, 0.0, 2.0, 0.0, 0.25);
        ledge.flags = flags;
        let block_from = |west: f32| {
            let mut block = Prism::rect(west, -0.5, west + 1.0, 0.5, 0.0, 0.7);
            block.flags = flags;
            plate_with(&[ledge.clone(), block])
        };
        let from = Vec3f {
            x: -0.05,
            y: 0.25,
            z: 0.0,
        };
        let to = Vec3f { x: 0.05, ..from };
        // With the block a pace off, it is a step: down a quarter metre.
        let clear = block_from(1.0);
        let down = one_way(&clear, from, to).expect("a step down off the ledge");
        assert!(
            down.y.abs() < 1e-4 && (down.x - 0.05).abs() < 1e-4,
            "{down:?}"
        );
        // With its side a hand inside the body's width: from the ledge it is
        // a step up, in nobody's way; from the ground it is a wall.
        let t = block_from(0.3);
        let free = |at: Vec3f| {
            t.obstacles()
                .is_free_at(flat(at), BODY_RADIUS, Span::on_foot(at.y))
        };
        assert!(free(from) && !free(down), "room on the ledge, none below");
        assert!(one_way(&t, from, to).is_none());
    }

    /// A place up a stair is asked where a body would stand on it. Somebody
    /// on a broad stair, and two on one spot two treads below them: the
    /// free place beside the first is three treads up, more than a step
    /// over the creature's feet. It is taken, and walked to tread by tread.
    /// (The place was asked at the footing a body finds there from the
    /// height the creature stood at: the ground under the stair, from where
    /// a jump is out of reach. It stood in the other for as long as their
    /// target stood there.)
    #[test]
    fn a_place_up_a_stair_is_asked_where_it_would_stand_on_it() {
        // Treads 0.3 m deep and 0.2 m high, rising to the east, 3.5 m wide.
        let treads: Vec<Prism> = (0..14)
            .map(|k| {
                let west = -2.2 + 0.3 * k as f32;
                let mut tread =
                    Prism::rect(west, -1.75, west + 0.3, 1.75, 0.0, 0.2 * (k + 1) as f32);
                tread.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                tread
            })
            .collect();
        let t = plate_with(&treads);
        let start = Instant::now();
        let on_tread = |x: f32, z: f32| t.footing(Vec3f { x, y: 3.0, z }, Vec3f { x, y: 3.0, z });
        let stands = on_tread(0.0, 0.0);
        let spot = on_tread(-0.6, 1.2);
        assert!((stands.y - 1.6).abs() < 1e-4 && (spot.y - 1.2).abs() < 1e-4);
        let first = striker(spot, start);
        let second = striker(spot, start);
        let id = second.id;
        let mut mobs = ring(vec![first, second]);
        let targets = [(PLAYER, stands)];
        let mut fought = Fought {
            nearest: f32::INFINITY,
            ..Fought::default()
        };
        make_room_tick(&mut mobs, &targets, &t, start + TICK, 1, &mut fought);
        let place = mobs[&id].spread.going_to().expect("it set off");
        let stood = on_tread(place.x, place.z);
        assert!(
            (stood.y - 1.8).abs() < 1e-4 && stood.y > spot.y + STEP_UP,
            "its place is {} m up",
            stood.y
        );
        for tick in 2..=80 {
            make_room_tick(
                &mut mobs,
                &targets,
                &t,
                start + TICK * tick,
                tick,
                &mut fought,
            );
        }
        let e = &mobs[&id];
        assert!(
            !e.spread.is_going()
                && e.pos.distance_to(stood) < 0.002
                && e.strikes_through_a_jump(e.pos, stands, crate::world::fall::JUMP_LIFT)
                && apart(&mobs) >= SPACING_M - 0.01,
            "it stands at {:?}, and they {} m apart",
            e.pos,
            apart(&mobs)
        );
        assert_eq!(fought.walks.get(&id), Some(&1), "{:?}", fought.walks);
    }

    /// And where the walk to a place ends is asked again, since a top over
    /// the place may be one the walk passes under. On ground that falls to
    /// the east, somebody stands on a block half a metre over two that
    /// stand on one spot west of them, further off than a jump allows. The
    /// places on their ring are lower still, under a deck whose top would
    /// do: the walk to each is one it takes (no step of it is worse than
    /// where it began), and ends under the deck, where a jump would take it
    /// out of its attack. Neither is taken; the place on the tighter ring
    /// is.
    #[test]
    fn a_place_under_a_deck_is_asked_where_the_walk_to_it_ends() {
        let lift = crate::world::fall::JUMP_LIFT;
        // 0.15 m down for every metre east.
        let mut profile = [0.0f32; 11];
        for (k, h) in profile.iter_mut().enumerate() {
            *h = 1.5 - 0.3 * k as f32;
        }
        let flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let mut block = Prism::rect(-0.25, -0.25, 0.25, 0.25, -1.0, 0.725);
        block.flags = flags;
        let mut deck = Prism::rect(-1.2, -1.6, -0.6, 1.6, 2.25, 2.35);
        deck.flags = flags;
        let t = ground(profile)
            .with_obstacles(Arc::new(Obstacles::from_prisms(&[block, deck]).unwrap()));
        let start = Instant::now();
        let stands = Vec3f {
            x: 0.0,
            y: 0.725,
            z: 0.0,
        };
        let spot = on(&t, -1.5, 0.0);
        assert!((stands.y - spot.y - 0.5).abs() < 1e-4, "{spot:?}");
        let first = striker(spot, start);
        let second = striker(spot, start);
        let id = second.id;
        // Where they stand a jump takes their target out of the reach they
        // strike from, and their own ring is the widest a jump allows.
        let e = &second;
        assert!(
            e.strikes(stands)
                && spot.distance_to(top_of_jump(stands, lift)) > e.melee_range() * STRIKES_WITHIN
        );
        let [Some(own), None, Some(tight)] = e.rings(stands, lift) else {
            panic!("{:?}", e.rings(stands, lift));
        };
        let own_places = places_round(flat(spot), flat(stands), own, &[flat(spot)], &[], 0.0);
        assert_eq!(own_places.len(), 2, "{own_places:?}");
        for p in &own_places {
            let under = on(&t, p.x, p.z);
            let on_deck = Vec3f { y: 2.35, ..under };
            assert!(
                !e.strikes_through_a_jump(under, stands, lift)
                    && e.strikes_through_a_jump(on_deck, stands, lift)
                    && t.footing(spot, under).y < spot.y - 0.05,
                "{p:?}"
            );
        }
        let mut mobs = ring(vec![first, second]);
        let targets = [(PLAYER, stands)];
        let mut fought = Fought {
            nearest: f32::INFINITY,
            ..Fought::default()
        };
        make_room_tick(&mut mobs, &targets, &t, start + TICK, 1, &mut fought);
        let ended_under = Held {
            ends: 2,
            ..Held::default()
        };
        assert_eq!(fought.held, ended_under);
        let place = mobs[&id].spread.going_to().expect("it set off");
        let out = place.xz_distance_to(stands);
        assert!((out - tight).abs() < 1e-3, "its place is {out} m out");
        for tick in 2..=80 {
            make_room_tick(
                &mut mobs,
                &targets,
                &t,
                start + TICK * tick,
                tick,
                &mut fought,
            );
        }
        let e = &mobs[&id];
        assert!(
            !e.spread.is_going()
                && e.pos.xz_distance_to(place) < 0.002
                && e.strikes_through_a_jump(e.pos, stands, lift)
                && apart(&mobs) >= SPACING_M - 0.01,
            "it stands at {:?}, and they {} m apart",
            e.pos,
            apart(&mobs)
        );
        assert_eq!(fought.held, ended_under);
    }

    /// What a step of the walk costs, in the town and on open ground: a
    /// measurement, run by name in release with `--nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn how_long_a_step_of_making_room_takes() {
        let town = crate::world::terrain::compiled()
            .clone()
            .with_obstacles(crate::world::obstacles::compiled_doors_open());
        let middle = crate::world::STARTER_SPAWN;
        for (name, t, at) in [
            ("the market", &town, middle),
            ("the open plate", &plate(), at(0.0, 0.0)),
        ] {
            let mut froms = Vec::new();
            for i in -40..=40 {
                for k in -40..=40 {
                    let (x, z) = (at.x + i as f32 * 0.5, at.z + k as f32 * 0.5);
                    let p = t.footing(Vec3f { x, y: at.y, z }, Vec3f { x, y: at.y, z });
                    if t.obstacles()
                        .is_free_at(flat(p), BODY_RADIUS, Span::on_foot(p.y))
                    {
                        froms.push(p);
                    }
                }
            }
            let began = Instant::now();
            let (mut asked, mut taken) = (0u32, 0u32);
            for _ in 0..5 {
                for p in &froms {
                    for (dx, dz) in [(0.1, 0.0), (0.0, 0.1), (-0.07, 0.07), (0.07, -0.07)] {
                        asked += 1;
                        let to = Vec3f {
                            x: p.x + dx,
                            z: p.z + dz,
                            ..*p
                        };
                        if one_way(t, *p, to).is_some() {
                            taken += 1;
                        }
                    }
                }
            }
            let took = began.elapsed().as_secs_f64();
            println!(
                "{name}: {asked} steps asked from {} spots, {taken} taken, {:.2} us a step",
                froms.len(),
                took * 1e6 / f64::from(asked)
            );
        }
    }
}
