//! Chasing by route (docs/design/mob_navigation.md, section 4).
//!
//! A world mob whose own walk does not get it to whoever it is after asks
//! the route map for a way (`routes::search`), and walks the way it is given
//! by its own feet, a whole lattice step at a time from place to place
//! (`search::take`): every step it takes on a route is a step the map was
//! made from. With no map, or no route, its chase is what it was. Pets and a
//! mob on its way home never ask.
//!
//! Rule C5 on a route (the design's 4.2): a creature on a route is held, in
//! every tick it is on one. It is worth what is left of its one second of
//! blows and then takes none until it has swung at somebody
//! (`Entity::let_go`). It gives up, as ever, when its clock has run its time
//! with nothing got on with; on a route a metre less of route before it is
//! what a metre nearer is anywhere else.
//!
//! Who asks, who answers, who walks:
//! - `Entity::wants_route`, from its chase, after a step that was held and
//!   with no way of its own in hand: at most twice a second, and never again
//!   after a "no" until whoever it is after, the block it stands in or a door
//!   has moved.
//! - `answer_all`, once a tick after the AI sweep: the questions that wait,
//!   the oldest first, a few a tick. One that waits is held meanwhile, as it
//!   was.
//! - `Entity::on_route`, its chase's step while it is on one.

use super::{target_pos, Entity};
use crate::world::connection::Vec3f;
use crate::world::routes::search::{self, Ask, Cursor, NoRoute, Route, WAYS_MOST};
use crate::world::terrain::Terrain;
use protocol::world::EntityId;
use std::collections::HashMap;
use std::time::Instant;

/// How often a creature asks the map for a way, at the most, seconds.
pub const ASKS_EVERY: f32 = 0.5;
/// How far whoever it is after moves from where its route leads before
/// another is asked for, metres.
pub const MOVED_OFF_M: f32 = 2.0;
/// How far they move before a "no" is asked again, metres.
const NO_GOOD_WITHIN_M: f32 = 0.5;
/// How often a creature on a route looks whether its own walk would get it
/// there by now, seconds.
const LOOKS_EVERY: f32 = 0.4;
/// The most searches one tick answers, and the most ways out they take up
/// between them: what a tick spends on routes at the most, however many ask.
pub const SEARCHES_A_TICK: u32 = 4;
pub const WAYS_A_TICK: u32 = 2 * WAYS_MOST;
/// How long a creature walks its routes, since something last let go of it,
/// before it is whole again as one that went home is (`Entity::tick_leash`),
/// seconds: as long as one that is kept out takes to give up. Whoever keeps
/// it walking that long with no blow struck has not worn it down meanwhile,
/// and has not rested at its cost.
///
/// Counted are the ticks it was on a route in, and no others: one that was
/// stunned in the open for a while, or went round a corner by itself, was in
/// a fight like any other meanwhile.
pub const HEALS_AFTER: f32 = crate::world::MOB_STUCK_SECS;

/// A creature's dealings with the route map.
#[derive(Debug, Default)]
pub struct Routed {
    /// The route it is on.
    on: Option<Box<OnRoute>>,
    /// Its question for the map, until the tick answers it.
    wants: Option<Wants>,
    /// When it was last answered.
    asked: Option<Instant>,
    /// The last "no", and what it was said of.
    no: Option<No>,
    /// How long it has walked its routes since something last let go of it
    /// (`Entity::let_go`), or since it was last made whole on one, seconds.
    walked_for: f32,
    /// Whether it was made whole in this tick, which its tick tells the
    /// world (`take_healed`).
    healed_now: bool,
}

#[derive(Debug)]
struct OnRoute {
    route: Route,
    cursor: Cursor,
    /// Whom it leads to, and where they stood when it was found.
    target: EntityId,
    to: Vec3f,
    /// Whether it stands on the route's first place yet.
    begun: bool,
    /// What it has in hand toward its next step, metres.
    carry: f32,
    /// How much of the route was before it when it last got a metre on.
    counted: f32,
    /// When it last looked whether its own walk gets it there.
    looked: Instant,
}

impl OnRoute {
    /// How far it still has to go, from `pos`, metres over the ground plane.
    fn left(&self, pos: Vec3f, first: Option<Vec3f>) -> f32 {
        let to_the_first = match first {
            Some(first) if !self.begun => pos.xz_distance_to(first),
            _ => 0.0,
        };
        to_the_first + self.route.left(&self.cursor)
    }
}

#[derive(Debug, Clone, Copy)]
struct Wants {
    target: EntityId,
    since: Instant,
}

/// There was no route: for whom, where they stood, the block the creature
/// stood in, and how the doors stood (`Obstacles::door_moves`).
#[derive(Debug, Clone, Copy)]
struct No {
    target: EntityId,
    to: Vec3f,
    from: Option<u32>,
    doors: u32,
}

impl Routed {
    /// Its chase has turned to somebody else, or is over: the route it was
    /// on led to nobody it is after, and its question was about them.
    pub(super) fn stop(&mut self) {
        self.on = None;
        self.wants = None;
    }

    /// Something let go of it (`Entity::let_go`: it swung, it ran free for
    /// its second, its fight is over): its time on routes is counted from
    /// nothing again. Turning to somebody else does not do that.
    pub(super) fn let_go(&mut self) {
        self.walked_for = 0.0;
    }

    /// Whether it is on a route to `target`.
    pub(super) fn leads_it_to(&self, target: EntityId) -> bool {
        self.on.as_ref().is_some_and(|on| on.target == target)
    }

    /// Whether it was healed on its route in this tick. Asked once a tick,
    /// by its tick, which tells every player its health.
    pub(super) fn take_healed(&mut self) -> bool {
        std::mem::take(&mut self.healed_now)
    }

    /// Whether it is on a route.
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn is_on(&self) -> bool {
        self.on.is_some()
    }

    /// Whether it has a question waiting for the tick.
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn waits(&self) -> bool {
        self.wants.is_some()
    }

    /// Whom its route leads to, and how many corners it has.
    #[cfg(test)]
    pub fn leads_to(&self) -> Option<(EntityId, usize)> {
        self.on
            .as_ref()
            .map(|on| (on.target, on.route.corners.len()))
    }

    /// The route it is on, as it lies on `terrain`: what the soaks hold a
    /// route to (`fuzzing/round.rs`).
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn laid(&self, terrain: &Terrain) -> Option<Laid> {
        let on = self.on.as_ref()?;
        let routes = terrain.routes()?;
        Some(Laid {
            target: on.target,
            to: on.to,
            corners: on
                .route
                .corners
                .iter()
                .map(|place| search::pos_of(routes, terrain, *place))
                .collect(),
            left: on.route.left(&on.cursor),
        })
    }

    /// Whether the last answer about `target` was that there is no way.
    #[cfg(test)]
    pub fn was_told_no(&self, target: EntityId) -> bool {
        self.no.is_some_and(|no| no.target == target)
    }
}

/// A route as it lies on the ground (`Routed::laid`).
#[cfg(any(test, feature = "fuzzing"))]
#[derive(Debug, Clone)]
pub struct Laid {
    /// Whom it leads to, and where they stood when it was found.
    pub target: EntityId,
    pub to: Vec3f,
    /// Where it turns (`None` for a corner that is no place of the map).
    pub corners: Vec<Option<Vec3f>>,
    /// How much of it is still before the creature, metres.
    pub left: f32,
}

/// What a tick's answering did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Answered {
    /// Searches run.
    pub searches: u32,
    /// Ways out they took up between them.
    pub ways: u32,
    /// Routes found.
    pub found: u32,
    /// Questions left for the next tick.
    pub waiting: u32,
}

/// Answers the questions that wait (`Entity::wants_route`), the oldest
/// first, within what a tick spends on routes (`SEARCHES_A_TICK`,
/// `WAYS_A_TICK`). The rest wait for the next tick, held meanwhile as they
/// were.
pub(crate) fn answer_all(
    enemies: &mut HashMap<EntityId, Entity>,
    targets: &[(EntityId, Vec3f)],
    terrain: &Terrain,
    now: Instant,
) -> Answered {
    answer_within(enemies, targets, terrain, now, WAYS_A_TICK)
}

/// `answer_all`, taking up `ways_a_tick` ways out at the most.
fn answer_within(
    enemies: &mut HashMap<EntityId, Entity>,
    targets: &[(EntityId, Vec3f)],
    terrain: &Terrain,
    now: Instant,
    ways_a_tick: u32,
) -> Answered {
    let mut answered = Answered::default();
    let Some(routes) = terrain.routes() else {
        for e in enemies.values_mut() {
            e.route.stop();
        }
        return answered;
    };
    // The map's own order is arbitrary: the one who has waited longest
    // first, and of two the lower number.
    let mut waiting: Vec<(Instant, EntityId)> = enemies
        .values()
        .filter_map(|e| e.route.wants.map(|wants| (wants.since, e.id)))
        .collect();
    waiting.sort_unstable();
    let mut ways_left = ways_a_tick;
    for (_, id) in waiting {
        let Some(e) = enemies.get_mut(&id) else {
            continue;
        };
        let Some(wants) = e.route.wants else {
            continue;
        };
        // Still after them, and they are somewhere.
        let at = target_pos(targets, wants.target)
            .filter(|_| e.target == Some(wants.target) && e.hunting() && !e.is_pet());
        let Some(at) = at else {
            e.route.wants = None;
            continue;
        };
        if answered.searches >= SEARCHES_A_TICK || ways_left == 0 {
            answered.waiting += 1;
            continue;
        }
        let ask = Ask {
            from: e.pos,
            to: at,
            reach: e.melee_range(),
            leash: e.leash_range(),
            opens_doors: e.mob.opens_doors(),
        };
        let most = ways_left.min(WAYS_MOST);
        let (found, spent) = search::find_within(routes, terrain, &ask, most);
        answered.searches += 1;
        answered.ways += spent.ways;
        ways_left = ways_left.saturating_sub(spent.ways);
        match found {
            Ok(route) => {
                answered.found += 1;
                e.take_route(terrain, route, wants.target, at, now);
            }
            // Cut short by what the tick had left, and not by its own
            // bound: asked again in the next, with a tick's whole share.
            Err(NoRoute::TooFar) if most < WAYS_MOST => {
                answered.waiting += 1;
                continue;
            }
            Err(_) => {
                e.route.on = None;
                e.route.no = Some(No {
                    target: wants.target,
                    to: at,
                    from: routes.locate(terrain, e.pos),
                    doors: terrain.obstacles().door_moves(),
                });
            }
        }
        e.route.wants = None;
        e.route.asked = Some(now);
    }
    answered
}

impl Entity {
    /// Its step after `target`, who is `at`, was held: whether it asks the
    /// map for a way to them. It asks where it has no way of its own in hand
    /// (a doorway it is making for, a door it stands at) and its own walk
    /// does not get it there (`kept_from`: round a tree or along a hedge to
    /// its end it goes by itself, as it always has).
    pub(super) fn wants_route(
        &mut self,
        terrain: &Terrain,
        target: EntityId,
        at: Vec3f,
        now: Instant,
    ) {
        let Some(routes) = terrain.routes() else {
            return;
        };
        if self.is_pet() || !self.hunting() || self.target != Some(target) {
            return;
        }
        if self.through.is_some() || self.held_at_door.is_some() {
            return;
        }
        if self.route.wants.is_some_and(|wants| wants.target == target) || !self.may_ask(now) {
            return;
        }
        let from = routes.locate(terrain, self.pos);
        let doors = terrain.obstacles().door_moves();
        let told_no = self.route.no.is_some_and(|no| {
            no.target == target
                && no.from == from
                && no.doors == doors
                && no.to.distance_to(at) <= NO_GOOD_WITHIN_M
        });
        if told_no || !self.kept_from(terrain, at) {
            return;
        }
        self.route.wants = Some(Wants { target, since: now });
    }

    /// Whether it was answered long enough ago to ask again.
    fn may_ask(&self, now: Instant) -> bool {
        self.route
            .asked
            .is_none_or(|at| now.duration_since(at).as_secs_f32() >= ASKS_EVERY)
    }

    /// The map's answer: `route`, to `target`, who stood at `to`. Its way is
    /// the route from here on: what it was doing about walls and doors by
    /// itself is over, and a door it had found led nowhere is a door again.
    fn take_route(
        &mut self,
        terrain: &Terrain,
        route: Route,
        target: EntityId,
        to: Vec3f,
        now: Instant,
    ) {
        let Some(cursor) = route.begin() else {
            return;
        };
        let first = terrain
            .routes()
            .and_then(|routes| search::pos_of(routes, terrain, cursor.at));
        let mut on = OnRoute {
            route,
            cursor,
            target,
            to,
            begun: false,
            carry: 0.0,
            counted: 0.0,
            looked: now,
        };
        let before_it = on.left(self.pos, first);
        // What it had in hand, and what it had got on since it last counted,
        // it keeps: a route found again every half second for somebody who
        // keeps moving is one walk to it, and one clock.
        let was = self
            .route
            .on
            .as_ref()
            .filter(|was| was.target == target)
            .map(|was| {
                let was_first = terrain
                    .routes()
                    .and_then(|routes| search::pos_of(routes, terrain, was.cursor.at));
                (
                    was.carry,
                    (was.counted - was.left(self.pos, was_first)).max(0.0),
                )
            });
        let (carry, got_on) = was.unwrap_or((0.0, 0.0));
        on.carry = carry;
        on.counted = before_it + got_on;
        self.route.on = Some(Box::new(on));
        self.route.no = None;
        (self.detour, self.look, self.through, self.shuns) = (None, None, None, None);
    }

    /// A tick of its chase after `target`, who is `at`, on its route: the
    /// steps of it that it has the pace for, by its own feet. False when it
    /// is on none, or on none any longer: its chase takes its step as ever.
    ///
    /// It is held in every tick it is on one (the module's note), and gives
    /// up when its clock has run out with no metre of the route got on.
    pub(super) fn on_route(
        &mut self,
        target: EntityId,
        at: Vec3f,
        targets: &[(EntityId, Vec3f)],
        dt: f32,
        now: Instant,
        terrain: &Terrain,
    ) -> bool {
        let Some(mut on) = self.route.on.take() else {
            return false;
        };
        let Some(routes) = terrain.routes() else {
            return false;
        };
        // What it saw of its own walk while something held it still on its
        // route (`held_still`) it saw from where it stood then.
        self.look = None;
        // (Off its route, here and below, its chase is its own again with
        // nothing in hand of ways it had found before: `take_route` put
        // those by, and it finds none on a route.)
        if on.target != target || (on.begun && on.route.ended(&on.cursor)) {
            self.route.stop();
            return false;
        }
        // They have come out where its own walk gets it to them: an ordinary
        // chase from here, in which it may be struck again once it has run
        // free for its second (`stuck_too_long`). Looked at every so often,
        // and before another route is asked for.
        let asks_again =
            on.to.distance_to(at) > MOVED_OFF_M && self.route.wants.is_none() && self.may_ask(now);
        if asks_again || now.duration_since(on.looked).as_secs_f32() >= LOOKS_EVERY {
            on.looked = now;
            if !self.kept_from(terrain, at) {
                self.route.stop();
                return false;
            }
        }
        // They have moved off where it leads: another is asked for, and this
        // one walked meanwhile.
        if asks_again {
            self.route.wants = Some(Wants { target, since: now });
        }
        on.carry += self.pace() * dt;
        let (mut refused_at, mut stepped) = (None, false);
        loop {
            // The place to step to, and the straight step to take where the
            // feet refuse a corner step inside a block.
            let (to, or) = if on.begun {
                match on.route.step(&on.cursor) {
                    Some(step) => step,
                    None => break,
                }
            } else {
                (on.cursor.at, None)
            };
            let Some(there) = search::pos_of(routes, terrain, to) else {
                refused_at = Some((to, or));
                break;
            };
            if on.carry < self.pos.xz_distance_to(there) {
                break;
            }
            let took = search::take(routes, terrain, self.pos, to)
                .map(|there| (to, there))
                .or_else(|| {
                    let or = or?;
                    Some((or, search::take(routes, terrain, self.pos, or)?))
                });
            let Some((to, there)) = took else {
                refused_at = Some((to, or));
                break;
            };
            on.carry -= self.pos.xz_distance_to(there);
            self.face_toward(there);
            self.pos = there;
            stepped = true;
            if on.begun {
                on.route.stepped(&mut on.cursor, to);
            } else {
                on.begun = true;
            }
        }
        if let Some((to, or)) = refused_at {
            // (It has the pace for that step and no more: it tries it again
            // in every tick it stands there, and does not burst on from it.)
            on.carry = search::pos_of(routes, terrain, to)
                .map_or(0.0, |there| self.pos.xz_distance_to(there));
            // The door its own feet are refused by, there or on the
            // straight step in its place: the feet's word and not the
            // map's (a leaf a hair off a row of the lattice refuses a step
            // in a block that names no door).
            let from = self.pos;
            let asks_for = |place: search::Place| {
                let there = search::pos_of(routes, terrain, place)?;
                super::feet_door(terrain, from, there)
            };
            let door = self
                .mob
                .opens_doors()
                .then(|| asks_for(to).or_else(|| or.and_then(asks_for)))
                .flatten();
            match door {
                // A door on its way that is shut: it stands at the leaf and
                // has it opened (tick/doors.rs), and walks on in the next
                // tick. Held all the while, so a door that does not open is
                // one more thing that keeps it out.
                Some(door) => self.held_at_door = Some(door),
                // Its feet do not take the route (a door shut since, on one
                // that opens none): its chase is its own again, and it asks
                // again in its time. (What it walked of the route this tick
                // was its tick's walk.)
                None => {
                    self.route.stop();
                    return stepped;
                }
            }
        }
        // Held, as on its way to a doorway (`step_on`): however freely it
        // steps along its route it is on no run at its target. A metre of
        // the route got on is progress, as a doorway come through is; a
        // metre nearer as the crow flies is not (a route leads away as often
        // as toward).
        let first = search::pos_of(routes, terrain, on.cursor.at);
        let before_it = on.left(self.pos, first);
        if before_it <= on.counted - crate::world::STUCK_PROGRESS_M {
            on.counted = before_it;
            self.came_through = true;
        }
        self.cut_off = true;
        self.route.on = Some(on);
        // So long on its routes with nothing having let go of it, it is whole
        // again, as one that gave up and went home would be: its wounds, who
        // gave them (the record a kill is credited by) and what burned on it
        // are gone. Whom it hates it keeps, and it walks on.
        self.route.walked_for += dt;
        // (A hair less: that many ticks do not add up to it to the last
        // digit.)
        if self.route.walked_for >= HEALS_AFTER - dt * 0.5 {
            self.route.walked_for = 0.0;
            self.route.healed_now = self.hp < self.max_hp;
            self.hp = self.max_hp;
            self.aggro.clear();
            self.active_dots.clear();
        }
        let dist = self.pos.distance_to(at);
        if self.stuck_too_long(super::Stride::Held, Some(target), dist, now) {
            self.give_up_on(target, targets, now, terrain);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::entity::EnemyState;
    use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
    use crate::world::routes::make;
    use crate::world::zones::MobTemplate;
    use std::sync::Arc;
    use std::time::Duration;

    const PLAYER: EntityId = 1;
    const TICK: Duration = Duration::from_millis(50);
    const DT: f32 = 0.05;

    fn template() -> MobTemplate {
        MobTemplate {
            name: "Test".into(),
            level: 1,
            hp: 50.0,
            dmg: 5,
            xp: 10,
            speed: 2.5,
            aggro: 10.0,
            leash: Some(60.0),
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

    fn at(x: f32, z: f32) -> Vec3f {
        Vec3f { x, y: 0.0, z }
    }

    /// A flat plate 32 m square with `prisms` on it, its doors shut, and its
    /// route map on it.
    fn world(prisms: &[Prism]) -> Terrain {
        let t = Terrain::flat(8, 4.0, 0.0).with_obstacles(Arc::new(
            Obstacles::from_prisms(prisms).expect("good prisms"),
        ));
        let (routes, _) = make::make(&t, &|_, _| true, None, 2, &|_| {});
        t.with_routes(Arc::new(routes))
    }

    /// A wall along z = 0 from far west of the plate to x = 14: the way
    /// round is by its east end. (A mob is not held to the plate, and walks
    /// round an end that stops at its edge.)
    fn the_fence() -> Prism {
        Prism::rect(-40.0, -0.2, 14.0, 0.2, 0.0, 3.0)
    }

    fn fence() -> Terrain {
        world(&[the_fence()])
    }

    /// A mob chasing the player from `pos`.
    fn chaser(pos: Vec3f, mob: MobTemplate, now: Instant) -> Entity {
        let mut e = Entity::from_spawn(0, pos, mob, now);
        e.threat.insert(PLAYER, 10.0);
        e.target = Some(PLAYER);
        e.transition(EnemyState::Chase, now);
        e
    }

    /// What a run of ticks saw of one mob.
    #[derive(Debug, Default)]
    struct Seen {
        /// Ticks it was on a route, and ticks of those it could be struck in.
        on_route: u32,
        struck_on_route: u32,
        /// Ticks before it first had a route in which it could be struck
        /// after it had been held.
        asked: u32,
        hits: u32,
        /// Ticks in which the world was told it had healed.
        healed: u32,
        ticks: u32,
    }

    /// One tick of the world for `e` alone: its AI, then the tick's answers.
    fn tick(
        e: &mut HashMap<EntityId, Entity>,
        player: Vec3f,
        now: Instant,
        t: &Terrain,
    ) -> (bool, bool, Answered) {
        let targets = [(PLAYER, player)];
        let (mut hit, mut healed) = (false, false);
        for mob in e.values_mut() {
            let events = mob.tick_ai(&targets, &[], &[], DT, now, t);
            hit |= events.hit.is_some();
            healed |= events.healed_home;
            // (The tick opens the door a creature stands at: tick/doors.rs.)
            if let Some(door) = mob.held_at_door.take() {
                t.obstacles().set_open(door, true);
            }
        }
        (hit, healed, answer_all(e, &targets, t, now))
    }

    /// Ticks until `until` says so or `most` have gone by.
    fn run(
        mobs: &mut HashMap<EntityId, Entity>,
        id: EntityId,
        player: Vec3f,
        start: Instant,
        t: &Terrain,
        most: u32,
        mut until: impl FnMut(&Entity, bool, Instant) -> bool,
    ) -> (Seen, Instant) {
        let mut seen = Seen::default();
        let mut now = start;
        for _ in 0..most {
            now += TICK;
            let (hit, healed, answered) = tick(mobs, player, now, t);
            let e = &mobs[&id];
            seen.ticks += 1;
            seen.asked += answered.searches;
            seen.hits += u32::from(hit);
            seen.healed += u32::from(healed);
            if e.route.is_on() {
                seen.on_route += 1;
                seen.struck_on_route += u32::from(!e.is_evading(now));
            }
            if until(e, hit, now) {
                break;
            }
        }
        (seen, now)
    }

    fn one(e: Entity) -> (HashMap<EntityId, Entity>, EntityId) {
        let id = e.id;
        (HashMap::from([(id, e)]), id)
    }

    /// Somebody behind a long wall: its own walk gives up on the way round,
    /// so it asks, is given the way by the wall's end, walks it and strikes.
    /// It is held all the way: it can be struck for its one second and not
    /// again until it has swung.
    #[test]
    fn a_mob_comes_round_a_wall_by_its_route_and_is_held_all_the_way() {
        let t = fence();
        let start = Instant::now();
        let player = at(-10.0, 3.0);
        let (mut mobs, id) = one(chaser(at(-10.0, -3.0), template(), start));
        let (seen, now) = run(&mut mobs, id, player, start, &t, 1_200, |_, hit, _| hit);
        let e = &mobs[&id];
        assert_eq!(seen.hits, 1, "it got there and swung: {seen:?} {e:?}");
        assert!(e.pos.distance_to(player) <= e.melee_range() * 1.2 + 1e-3);
        assert!(e.pos.z > 0.2, "on the far side of the wall: {:?}", e.pos);
        // By its route to the wall's end, some twenty-five metres at two and
        // a half a second; from there its own walk gets it to them, and it
        // is chased by as anybody is.
        assert!((180..=240).contains(&seen.on_route), "{seen:?}");
        // Its one second, twenty ticks, and not a tick more.
        assert!(seen.struck_on_route <= 20, "{seen:?}");
        // Its swing lets go of it.
        assert!(!e.is_evading(now) && !e.route.is_on());
        assert_eq!(seen.asked, 1, "one question, one answer: {seen:?}");
    }

    /// With no map on the ground its chase is what it was: held at the wall,
    /// it gives up.
    #[test]
    fn with_no_map_its_chase_is_what_it_was() {
        let t = Terrain::flat(8, 4.0, 0.0).with_obstacles(Arc::new(
            Obstacles::from_prisms(&[the_fence()]).expect("a good prism"),
        ));
        let start = Instant::now();
        let (mut mobs, id) = one(chaser(at(-10.0, -3.0), template(), start));
        let (seen, _) = run(
            &mut mobs,
            id,
            at(-10.0, 3.0),
            start,
            &t,
            1_200,
            |e, _, _| e.state != EnemyState::Chase,
        );
        let e = &mobs[&id];
        assert_eq!(
            (seen.hits, seen.on_route, seen.asked),
            (0, 0, 0),
            "{seen:?}"
        );
        assert_eq!(e.state, EnemyState::Leash, "it gave up: {e:?}");
    }

    /// Round a tree it goes by itself and asks nothing.
    #[test]
    fn round_a_tree_it_asks_nothing() {
        let t = world(&[Prism::rect(-0.4, -0.4, 0.4, 0.4, 0.0, 3.0)]);
        let start = Instant::now();
        let (mut mobs, id) = one(chaser(at(-8.0, 0.0), template(), start));
        let (seen, _) = run(&mut mobs, id, at(8.0, 0.0), start, &t, 600, |_, hit, _| hit);
        assert_eq!(
            (seen.hits, seen.asked, seen.on_route),
            (1, 0, 0),
            "{seen:?}"
        );
    }

    /// Whoever comes out into the open is chased as anybody is: off the
    /// route, and after a second of running free it can be struck again.
    #[test]
    fn it_leaves_its_route_when_its_own_walk_gets_it_there() {
        let t = fence();
        let start = Instant::now();
        let (mut mobs, id) = one(chaser(at(-10.0, -3.0), template(), start));
        let (seen, now) = run(&mut mobs, id, at(-10.0, 3.0), start, &t, 400, |e, _, _| {
            e.route.is_on() && e.pos.x > 0.0
        });
        assert!(seen.on_route > 0, "on its way round: {seen:?}");
        assert!(mobs[&id].is_evading(now), "held on its route");
        // They come back over the wall, to its own side.
        let player = at(-12.0, -6.0);
        let (after, now) = run(&mut mobs, id, player, now, &t, 400, |e, _, now| {
            !e.is_evading(now)
        });
        let e = &mobs[&id];
        assert!(!e.route.is_on(), "{:?}", e.route);
        // Off its route at once (it looks before it asks again), and no
        // longer evading half a second after its last held step
        // (`EVADE_REFUSAL_RECENT_SECS`), as any mob that comes free is.
        assert!((10..=12).contains(&after.ticks), "{after:?}");
        assert_eq!(after.asked, 0, "it looked before it asked: {after:?}");
        assert!(!e.is_evading(now));
        let (last, _) = run(&mut mobs, id, player, now, &t, 600, |_, hit, _| hit);
        assert_eq!(last.hits, 1, "{last:?}");
    }

    /// A pet asks nothing, and neither does a mob with a doorway of its own
    /// in hand.
    #[test]
    fn a_pet_asks_nothing() {
        let t = fence();
        let now = Instant::now();
        let mut pet = chaser(at(-10.0, -3.0), template(), now);
        pet.owner = Some(7);
        pet.wants_route(&t, PLAYER, at(-10.0, 3.0), now);
        assert!(!pet.route.waits());
        let mut mob = chaser(at(-10.0, -3.0), template(), now);
        mob.wants_route(&t, PLAYER, at(-10.0, 3.0), now);
        assert!(mob.route.waits(), "a mob behind the wall does");
        // One with a doorway of its own in hand, or standing at a door, asks
        // nothing: it has a way.
        let mut at_a_door = chaser(at(-10.0, -3.0), template(), now);
        at_a_door.held_at_door = Some(3);
        at_a_door.wants_route(&t, PLAYER, at(-10.0, 3.0), now);
        assert!(!at_a_door.route.waits());
        // Nor one that is after somebody else by now, or on its way home.
        let mut turned = chaser(at(-10.0, -3.0), template(), now);
        turned.wants_route(&t, 2, at(-10.0, 3.0), now);
        assert!(!turned.route.waits());
        let mut home = chaser(at(-10.0, -3.0), template(), now);
        home.transition(EnemyState::Leash, now);
        home.wants_route(&t, PLAYER, at(-10.0, 3.0), now);
        assert!(!home.route.waits());
    }

    /// A room with one door, in its west wall (door 0), shut.
    fn room() -> Terrain {
        world(&[
            Prism::rect(3.8, 3.8, 4.2, 7.3, 0.0, 3.0),
            Prism::rect(3.8, 8.7, 4.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 11.8, 12.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 3.8, 12.2, 4.2, 0.0, 3.0),
            Prism::rect(11.8, 3.8, 12.2, 12.2, 0.0, 3.0),
            Prism::door(3.9, 7.3, 4.1, 8.7, 0.0, 2.2),
        ])
    }

    fn opens(doors: bool) -> MobTemplate {
        MobTemplate {
            opens_doors: Some(doors),
            ..template()
        }
    }

    /// The mob's question, put to the map now, and what came of it.
    fn asked(
        mobs: &mut HashMap<EntityId, Entity>,
        id: EntityId,
        player: Vec3f,
        t: &Terrain,
        now: Instant,
    ) {
        let e = mobs.get_mut(&id).expect("the mob");
        e.route.wants = Some(Wants {
            target: PLAYER,
            since: now,
        });
        answer_all(mobs, &[(PLAYER, player)], t, now);
    }

    /// One that opens doors is given the way through a shut one. Where its
    /// feet are refused at the leaf it asks for the door, on its route still,
    /// and when the tick has opened it goes in.
    #[test]
    fn one_that_opens_doors_has_a_door_on_its_route_opened() {
        let t = room();
        let start = Instant::now();
        let player = at(9.0, 9.0);
        // A pace before the door.
        let (mut mobs, id) = one(chaser(at(3.0, 8.0), opens(true), start));
        asked(&mut mobs, id, player, &t, start);
        assert!(
            mobs[&id].route.is_on(),
            "a way by the door: {:?}",
            mobs[&id].route
        );
        assert!(!t.obstacles().is_open(0));
        let targets = [(PLAYER, player)];
        let mut now = start;
        let mut stood_at = None;
        // (Before it next looks whether its own walk gets it there: one that
        // opens doors takes that walk as if they stood open, and where it
        // does get there by one it goes on by itself, as it did before.)
        for _ in 0..7 {
            now += TICK;
            let e = mobs.get_mut(&id).expect("the mob");
            let _ = e.tick_ai(&targets, &[], &[], DT, now, &t);
            if let Some(door) = e.held_at_door {
                stood_at = Some((door, e.pos));
                break;
            }
        }
        let (door, stood) = stood_at.expect("it came to the leaf and asked for the door");
        assert_eq!(door, 0);
        assert!(stood.x < 3.6 && (stood.z - 8.0).abs() < 0.8, "{stood:?}");
        assert!(mobs[&id].route.is_on());
        // Opened for it (the helper does what tick/doors.rs does), it goes in.
        let (seen, _) = run(&mut mobs, id, player, now, &t, 600, |_, hit, _| hit);
        assert_eq!(seen.hits, 1, "{seen:?}");
        assert!(t.obstacles().is_open(0));
        assert!(mobs[&id].pos.x > 4.2, "inside: {:?}", mobs[&id].pos);
    }

    fn slab(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Prism {
        Prism {
            flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
            ..Prism::rect(x0, z0, x1, z1, base, top)
        }
    }

    /// The room, with a stair in it up to a deck 2.4 m over its floor:
    /// somebody up there is out of reach of every straight walk, so a mob's
    /// own walk never gets it to them, door or no door.
    fn upstairs() -> Terrain {
        let mut prisms = vec![
            Prism::rect(3.8, 3.8, 4.2, 7.3, 0.0, 3.0),
            Prism::rect(3.8, 8.7, 4.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 11.8, 12.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 3.8, 12.2, 4.2, 0.0, 3.0),
            Prism::rect(11.8, 3.8, 12.2, 12.2, 0.0, 3.0),
            Prism::door(3.9, 7.3, 4.1, 8.7, 0.0, 2.2),
        ];
        prisms.extend((0..6).map(|k| {
            let x = 5.0 + 0.6 * k as f32;
            slab(x, 9.6, x + 0.6, 11.6, 0.0, 0.4 * (k + 1) as f32)
        }));
        prisms.push(slab(8.6, 9.6, 11.6, 11.6, 2.2, 2.4));
        world(&prisms)
    }

    fn on_the_deck() -> Vec3f {
        Vec3f {
            x: 10.0,
            y: 2.4,
            z: 10.6,
        }
    }

    /// Through a door and up a stair, which no walk of its own ever took it:
    /// by its route all the way, held all the way.
    #[test]
    fn it_follows_through_a_door_and_up_a_stair() {
        for doors in [true, false] {
            let t = upstairs();
            // (An animal goes by the door only where it stands open.)
            if !doors {
                t.obstacles().set_open(0, true);
            }
            let start = Instant::now();
            let player = on_the_deck();
            let (mut mobs, id) = one(chaser(at(8.0, 0.0), opens(doors), start));
            let (seen, now) = run(&mut mobs, id, player, start, &t, 1_200, |_, hit, _| hit);
            let e = &mobs[&id];
            assert_eq!(seen.hits, 1, "opens doors {doors}: {seen:?} {:?}", e.route);
            assert!((e.pos.y - 2.4).abs() < 0.01, "on the deck: {:?}", e.pos);
            assert!(t.obstacles().is_open(0));
            // Some fourteen metres of route, at two and a half a second.
            assert!(seen.on_route > 90, "{seen:?}");
            assert!(seen.struck_on_route <= 20, "{seen:?}");
            assert!(!e.route.is_on() && !e.is_evading(now));
        }
    }

    /// A door that is not opened for it is one more thing that keeps it out:
    /// it stands at the leaf on its route, held, asks for the door every
    /// tick, and gives up in its time.
    #[test]
    fn at_a_door_that_does_not_open_it_gives_up() {
        let t = upstairs();
        let start = Instant::now();
        let player = on_the_deck();
        let (mut mobs, id) = one(chaser(at(8.0, 0.0), opens(true), start));
        let targets = [(PLAYER, player)];
        let (mut now, mut asked_for, mut struck, mut on_route) = (start, 0, 0, 0);
        for _ in 0..1_200 {
            now += TICK;
            {
                let e = mobs.get_mut(&id).expect("the mob");
                let _ = e.tick_ai(&targets, &[], &[], DT, now, &t);
                // (Nothing opens it.)
                asked_for += u32::from(e.held_at_door.take().is_some());
                // (Before it is held it runs at them freely, and is struck
                // as any mob is.)
                struck += u32::from(e.route.is_on() && !e.is_evading(now));
                on_route += u32::from(e.route.is_on());
                if e.state != EnemyState::Chase {
                    break;
                }
            }
            answer_all(&mut mobs, &targets, &t, now);
        }
        let e = &mobs[&id];
        assert_eq!(e.state, EnemyState::Leash, "{:?}", e.route);
        assert!(!e.route.is_on() && e.target.is_none());
        assert!(!t.obstacles().is_open(0) && e.pos.x < 3.8, "{:?}", e.pos);
        // Some seven seconds at the leaf, asking every tick; on its route
        // from the first tick it was held to the last.
        assert!((125..=145).contains(&asked_for), "{asked_for}");
        assert!(on_route > asked_for, "{on_route}");
        // And its one second of blows in all, from the first tick it was
        // held.
        assert!(struck <= 20, "{struck}");
    }

    /// Whoever opens the door it stands at lets it in at its own pace: what
    /// it had no use for at the leaf is not saved up for a rush.
    #[test]
    fn a_door_opened_late_lets_it_in_at_its_own_pace() {
        let t = upstairs();
        let start = Instant::now();
        let player = on_the_deck();
        let (mut mobs, id) = one(chaser(at(3.0, 8.0), opens(true), start));
        asked(&mut mobs, id, player, &t, start);
        let targets = [(PLAYER, player)];
        let (mut now, mut at_the_leaf, mut inside) = (start, 0, 0);
        for _ in 0..200 {
            now += TICK;
            let e = mobs.get_mut(&id).expect("the mob");
            let before = e.pos;
            let _ = e.tick_ai(&targets, &[], &[], DT, now, &t);
            assert!(e.route.is_on(), "{:?}", e.pos);
            // The step it had the pace for, and a tick's walk.
            assert!(
                e.pos.xz_distance_to(before) <= 0.29 + 2.5 * DT,
                "from {before:?} to {:?} in a tick",
                e.pos
            );
            at_the_leaf += u32::from(e.held_at_door.take().is_some());
            // (Three seconds nobody opens it.)
            if at_the_leaf == 60 {
                t.obstacles().set_open(0, true);
            }
            inside += u32::from(e.pos.x > 4.6);
            if inside > 10 {
                break;
            }
        }
        assert_eq!((at_the_leaf, inside), (60, 11), "{:?}", mobs[&id].pos);
    }

    /// One that opens no doors is given no way through a shut one, and does
    /// not ask again until something has moved; through an open one it goes
    /// like anybody; and one shut in its face ends its route.
    #[test]
    fn one_that_opens_none_goes_by_an_open_door_only() {
        let t = room();
        let start = Instant::now();
        let player = at(9.0, 9.0);
        let (mut mobs, id) = one(chaser(at(8.0, 0.0), opens(false), start));
        asked(&mut mobs, id, player, &t, start);
        assert!(!mobs[&id].route.is_on());
        assert!(mobs[&id].route.was_told_no(PLAYER));
        // The same question is not put again...
        let later = start + Duration::from_secs(5);
        let e = mobs.get_mut(&id).expect("the mob");
        e.wants_route(&t, PLAYER, player, later);
        assert!(!e.route.waits(), "told no, and nothing has moved");
        // ...until they have moved,
        e.wants_route(&t, PLAYER, at(9.0, 10.0), later);
        assert!(e.route.waits());
        e.route.wants = None;
        // or it has, to another block,
        let (here, there) = (e.pos, at(-8.0, -8.0));
        let routes = t.routes().expect("a map");
        assert_ne!(routes.locate(&t, here), routes.locate(&t, there));
        e.pos = there;
        e.wants_route(&t, PLAYER, player, later);
        assert!(e.route.waits());
        e.route.wants = None;
        e.pos = here;
        // or a door has.
        assert!(t.obstacles().set_open(0, true));
        e.wants_route(&t, PLAYER, player, later);
        assert!(e.route.waits());
        answer_all(&mut mobs, &[(PLAYER, player)], &t, later);
        assert!(mobs[&id].route.is_on(), "by the open door");
        assert_eq!(mobs[&id].route.leads_to().map(|(to, _)| to), Some(PLAYER));
        // Shut in its face, the leaf stops its feet: off its route, and
        // nothing is asked of the door.
        t.obstacles().set_open(0, false);
        let targets = [(PLAYER, player)];
        let mut now = later;
        for _ in 0..600 {
            now += TICK;
            let e = mobs.get_mut(&id).expect("the mob");
            let _ = e.tick_ai(&targets, &[], &[], DT, now, &t);
            assert_eq!(e.held_at_door, None, "an animal asks for no door");
            if !e.route.is_on() {
                break;
            }
        }
        let e = &mobs[&id];
        assert!(!e.route.is_on() && e.pos.x < 3.8, "{:?}", e.pos);
        assert!(!t.obstacles().is_open(0));
        // (Off it at the leaf, and not eight seconds later when it gives up:
        // its chase is its own again, and may find another way.)
        assert_eq!(e.state, EnemyState::Chase);
    }

    /// A corner step of its route that its feet refuse it takes as a straight
    /// one, and is on its route still. (On the zone it is one such step in a
    /// million, on steep hillsides. Here a post stands so that a body clips it
    /// between two places and not on either, in a block laid by hand over the
    /// one place beside them where nobody stands.)
    #[test]
    fn a_corner_step_its_feet_refuse_it_takes_as_a_straight_one() {
        use crate::world::routes::{point, Block, Routes, NO_DOOR};
        // From (10, 10) toward (30, 30); the post beside the step from
        // (12, 12) to (13, 13), on the side of (13, 12).
        let ((ax, az), (bx, bz)) = (point(12, 12), point(13, 13));
        let off = 0.38 * std::f32::consts::FRAC_1_SQRT_2;
        let (x, z) = ((ax + bx) * 0.5 + off, (az + bz) * 0.5 - off);
        let post = Prism::rect(x - 2e-3, z - 2e-3, x + 2e-3, z + 2e-3, 0.0, 3.0);
        let block = Block {
            tile: (0, 0),
            x0: 5,
            z0: 5,
            x1: 40,
            z1: 40,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let t = Terrain::flat(8, 4.0, 0.0)
            .with_obstacles(Arc::new(
                Obstacles::from_prisms(&[post]).expect("a good prism"),
            ))
            .with_routes(Arc::new(Routes::from_parts(vec![block], vec![vec![]])));
        let spot = |i: i32| {
            let (x, z) = point(i, i);
            at(x, z)
        };
        let place = |ix: i32, iz: i32| search::Place { block: 0, ix, iz };
        let routes = t.routes().expect("a map");
        assert!(search::take(routes, &t, spot(12), place(13, 13)).is_none());
        assert!(search::take(routes, &t, spot(12), place(12, 13)).is_some());
        assert!(search::take(routes, &t, spot(12), place(13, 12)).is_none());
        let start = Instant::now();
        let (mut mobs, id) = one(chaser(spot(10), template(), start));
        asked(&mut mobs, id, spot(30), &t, start);
        // (A tick before it looks whether its own walk gets it there.)
        let mut now = start;
        for tick in 0..7 {
            now += TICK;
            let targets = [(PLAYER, spot(30))];
            let e = mobs.get_mut(&id).expect("the mob");
            let _ = e.tick_ai(&targets, &[], &[], DT, now, &t);
            assert!(e.route.is_on(), "tick {tick}, at {:?}", e.pos);
        }
        // Two corner steps and the straight one: 0.77 m of its 0.875.
        let (x, z) = point(12, 13);
        assert!(mobs[&id].pos.xz_distance_to(at(x, z)) < 1e-3);
    }

    /// What it saw of its own walk while it stood rooted on its route is of
    /// where it stood: it is asked again when it walks, and whoever comes
    /// out into the open is run at.
    #[test]
    fn what_it_saw_standing_on_its_route_does_not_keep_it_on_it() {
        let t = fence();
        let start = Instant::now();
        let player = at(-10.0, 3.0);
        let (mut mobs, id) = one(chaser(at(-10.0, -3.0), template(), start));
        let (_, now) = run(&mut mobs, id, player, start, &t, 400, |e, _, _| {
            e.route.is_on() && e.pos.x > 0.0
        });
        let e = mobs.get_mut(&id).expect("the mob");
        assert!(e.way_shut(&t, player), "no walk of its own gets it there");
        assert!(e.look.is_some());
        // They come back over the wall, to its own side.
        let (after, _) = run(&mut mobs, id, at(-12.0, -6.0), now, &t, 9, |e, _, _| {
            !e.route.is_on()
        });
        assert!(!mobs[&id].route.is_on(), "{after:?}");
        assert_eq!(after.asked, 0, "it looked, and asked for no other route");
    }

    /// A tick answers a few and the rest wait, the longest first.
    #[test]
    fn a_tick_answers_a_few_and_the_rest_wait() {
        let t = fence();
        let start = Instant::now();
        let player = at(-10.0, 3.0);
        let mut mobs = HashMap::new();
        let mut ids = Vec::new();
        for k in 0..7u32 {
            let mut e = chaser(at(-14.0 + k as f32, -3.0), template(), start);
            // The later a mob was made, the longer it has waited.
            e.route.wants = Some(Wants {
                target: PLAYER,
                since: start - Duration::from_millis(u64::from(k) * 10),
            });
            ids.push(e.id);
            mobs.insert(e.id, e);
        }
        let first = answer_all(&mut mobs, &[(PLAYER, player)], &t, start);
        assert_eq!(first.searches, SEARCHES_A_TICK);
        assert_eq!(
            (first.found, first.waiting),
            (SEARCHES_A_TICK, 7 - SEARCHES_A_TICK)
        );
        assert!(first.ways <= WAYS_A_TICK);
        let answered: Vec<bool> = ids.iter().map(|id| mobs[id].route.is_on()).collect();
        assert_eq!(answered, [false, false, false, true, true, true, true]);
        let waits: Vec<bool> = ids.iter().map(|id| mobs[id].route.waits()).collect();
        assert_eq!(waits, [true, true, true, false, false, false, false]);
        let second = answer_all(&mut mobs, &[(PLAYER, player)], &t, start + TICK);
        assert_eq!((second.searches, second.found, second.waiting), (3, 3, 0));
        assert!(ids.iter().all(|id| mobs[id].route.is_on()));
        // A question about somebody it is no longer after, or who is gone,
        // is dropped unasked.
        let e = mobs.get_mut(&ids[0]).expect("the mob");
        e.route.wants = Some(Wants {
            target: 9,
            since: start,
        });
        let third = answer_all(&mut mobs, &[(PLAYER, player)], &t, start + TICK * 2);
        assert_eq!(third, Answered::default());
        assert!(!mobs[&ids[0]].route.waits());
        // (Somebody else who is there as much as the one it is after.)
        let e = mobs.get_mut(&ids[0]).expect("the mob");
        e.route.wants = Some(Wants {
            target: 9,
            since: start,
        });
        let both = [(PLAYER, player), (9, at(-6.0, 3.0))];
        let fourth = answer_all(&mut mobs, &both, &t, start + TICK * 3);
        assert_eq!(fourth, Answered::default());
        assert!(!mobs[&ids[0]].route.waits());
        assert_eq!(
            mobs[&ids[0]].route.leads_to().map(|(to, _)| to),
            Some(PLAYER)
        );
    }

    /// However many ask, a tick takes up no more ways out than its share. A
    /// search the share cuts short is no answer: it is put again in the
    /// next, with a whole one.
    #[test]
    fn a_search_cut_short_by_the_ticks_share_waits_for_the_next() {
        let t = fence();
        let start = Instant::now();
        let targets = [(PLAYER, at(-10.0, 3.0))];
        let waiting = |k: u32| {
            let mut e = chaser(at(-14.0 + k as f32, -3.0), template(), start);
            e.route.wants = Some(Wants {
                target: PLAYER,
                since: start + TICK * k,
            });
            e
        };
        let (mut alone, _) = one(waiting(0));
        let one_takes = answer_all(&mut alone, &targets, &t, start).ways;
        assert!(one_takes > 2, "{one_takes}");
        let mut mobs = HashMap::new();
        let ids: Vec<EntityId> = (0..3)
            .map(|k| {
                let e = waiting(k);
                let id = e.id;
                mobs.insert(id, e);
                id
            })
            .collect();
        // Enough for the first of them, and two more.
        let share = one_takes + 2;
        let first = answer_within(&mut mobs, &targets, &t, start, share);
        assert_eq!(
            first,
            Answered {
                searches: 2,
                ways: share,
                found: 1,
                waiting: 2,
            }
        );
        let stands = |mobs: &HashMap<EntityId, Entity>| -> Vec<(bool, bool, bool)> {
            ids.iter()
                .map(|id| &mobs[id].route)
                .map(|r| (r.is_on(), r.waits(), r.was_told_no(PLAYER)))
                .collect()
        };
        let (on, waits) = ((true, false, false), (false, true, false));
        assert_eq!(stands(&mobs), [on, waits, waits]);
        let second = answer_all(&mut mobs, &targets, &t, start + TICK);
        assert_eq!((second.searches, second.found, second.waiting), (2, 2, 0));
        assert_eq!(stands(&mobs), [on, on, on]);
    }

    /// Somebody who moves off where the route leads is asked after again, no
    /// more often than twice a second, and the mob walks on meanwhile; a new
    /// state or a new target ends the route.
    #[test]
    fn whoever_moves_off_the_routes_end_is_asked_after_again() {
        let t = fence();
        let start = Instant::now();
        let (mut mobs, id) = one(chaser(at(-10.0, -3.0), template(), start));
        let (first, mut now) = run(&mut mobs, id, at(-10.0, 3.0), start, &t, 400, |e, _, _| {
            e.route.is_on()
        });
        assert_eq!(first.asked, 1, "{first:?}");
        // They walk off from the wall at four metres a second: two metres
        // from where the last route led every half second. (The mob is far
        // from the wall's end all the while: no walk of its own gets it
        // there.)
        let (mut asked_again, mut walked_on) = (0, 0);
        for k in 0..50 {
            let player = at(-10.0, 3.0 + 0.2 * k as f32);
            now += TICK;
            let before = mobs[&id].pos;
            let (_, _, answered) = tick(&mut mobs, player, now, &t);
            asked_again += answered.searches;
            assert_eq!(answered.searches, answered.found);
            let e = &mobs[&id];
            assert!(e.route.is_on(), "tick {k}");
            walked_on += u32::from(e.pos.x > before.x);
        }
        assert!((4..=5).contains(&asked_again), "{asked_again}");
        // Its pace all the while: a lattice step in most ticks.
        assert!(walked_on >= 28, "{walked_on}");
        let e = &mobs[&id];
        assert!(
            (e.pos.x - (-10.0 + 50.0 * 0.125)).abs() < 0.5,
            "{:?}",
            e.pos
        );
        assert!(e.is_evading(now));
        // A new target, or a new state, ends it.
        let e = mobs.get_mut(&id).expect("the mob");
        e.turn_to(Some(2), 5.0, false, now);
        assert!(!e.route.is_on());
        asked(&mut mobs, id, at(-10.0, 3.0), &t, now);
        let e = mobs.get_mut(&id).expect("the mob");
        assert!(e.route.is_on());
        e.transition(EnemyState::Leash, now);
        assert!(!e.route.is_on() && !e.route.waits());
    }

    /// Somebody who shuffles about where the route ends (a pace or two, never
    /// more than `MOVED_OFF_M`) is not asked after again: the route still
    /// leads to them.
    #[test]
    fn whoever_shuffles_at_the_routes_end_is_not_asked_after_again() {
        let t = fence();
        let start = Instant::now();
        let (mut mobs, id) = one(chaser(at(-10.0, -3.0), template(), start));
        let (_, mut now) = run(&mut mobs, id, at(-10.0, 3.0), start, &t, 400, |e, _, _| {
            e.route.is_on()
        });
        for k in 0..100 {
            let player = at(-10.0 + [0.0, 1.0, 1.9, 1.0][k / 5 % 4], 3.0);
            now += TICK;
            let (_, _, answered) = tick(&mut mobs, player, now, &t);
            assert_eq!(answered, Answered::default(), "tick {k}");
            assert!(mobs[&id].route.is_on(), "tick {k}");
        }
    }

    /// A slow creature after somebody who keeps moving gets less than a metre
    /// on between one route and the next. It gets on all the same: what it had
    /// got on by the last counts by the new one, and it does not give up.
    #[test]
    fn a_metre_got_on_over_two_routes_is_a_metre() {
        let t = fence();
        let start = Instant::now();
        let slow = MobTemplate {
            speed: 1.6,
            ..template()
        };
        let (mut mobs, id) = one(chaser(at(-10.0, -3.0), slow, start));
        let (mut now, mut asked, mut on) = (start, 0, 0);
        for k in 0..260u32 {
            // To and fro behind the wall, two metres and a half every half
            // second: 0.8 m of its walk.
            let player = at(if (k / 10) % 2 == 0 { -10.0 } else { -12.5 }, 3.0);
            now += TICK;
            let (_, _, answered) = tick(&mut mobs, player, now, &t);
            asked += answered.searches;
            let e = &mobs[&id];
            assert_eq!(e.state, EnemyState::Chase, "tick {k}, at {:?}", e.pos);
            on += u32::from(e.route.is_on());
        }
        assert!(
            asked > 20 && on > 200,
            "{asked} asked, {on} ticks on routes"
        );
    }

    /// A mob after the player with wounds on it, and the record of who gave
    /// them.
    fn wounded(pos: Vec3f, now: Instant) -> Entity {
        let mut e = chaser(pos, template(), now);
        e.hp = 20.0;
        e.aggro.insert(PLAYER, 30.0);
        e
    }

    /// On its routes as long as it takes one that is kept out to give up, it
    /// is whole again where it walks, as one that went home would be: its
    /// wounds and who gave them are gone, and the world is told. Whom it hates
    /// it keeps, and it walks on. Its swing, which lets go of it, begins its
    /// time again.
    #[test]
    fn held_on_its_routes_as_long_as_it_takes_to_give_up_it_is_whole_again() {
        let t = fence();
        let start = Instant::now();
        let player = at(-10.0, 3.0);
        let (mut mobs, id) = one(wounded(at(-10.0, -3.0), start));
        // Seven seconds: on its route, wounded as it was.
        let (early, now) = run(&mut mobs, id, player, start, &t, 140, |_, _, _| false);
        let e = &mobs[&id];
        assert!(e.route.is_on() && e.hp == 20.0 && e.aggro.len() == 1);
        assert_eq!(early.healed, 0, "{early:?}");
        // Three more, and it is whole; it is after them still, held as it was.
        // What burns on it goes with its wounds.
        mobs.get_mut(&id)
            .expect("the mob")
            .apply_dot(crate::world::entity::ActiveDot {
                name: "Entangle".into(),
                caster: PLAYER,
                dps: 1.0,
                dmg_type: protocol::world::DamageType::Physical,
                remaining: 60.0,
                tick_acc: 0.0,
                ticks_left: 0,
            });
        let (then, now) = run(&mut mobs, id, player, now, &t, 60, |_, _, _| false);
        let e = &mobs[&id];
        assert_eq!(then.healed, 1, "told, once: {then:?}");
        assert!(e.hp == e.max_hp && e.aggro.is_empty(), "{} hp", e.hp);
        assert!(e.active_dots.is_empty(), "{:?}", e.active_dots);
        assert!(e.route.is_on() && e.target == Some(PLAYER) && e.threat.contains_key(&PLAYER));
        assert!(e.is_evading(now));
        // (Nothing wounds one that is held. Were it wounded all the same, the
        // rest of this way is too short to make it whole a second time.)
        mobs.get_mut(&id).expect("the mob").hp = 30.0;
        let (rest, _) = run(&mut mobs, id, player, now, &t, 1_200, |_, hit, _| hit);
        let e = &mobs[&id];
        assert_eq!((rest.hits, rest.healed), (1, 0), "{rest:?}");
        assert!(rest.on_route > 20, "{rest:?}");
        assert_eq!(e.hp, 30.0);
        assert_eq!(e.route.walked_for, 0.0, "let go by its swing");
    }

    /// Only its time on routes counts. One that is stunned on its route, or
    /// that goes round by itself for a while, is no nearer to being whole
    /// for that; and once it is on a route again, what it had walked before
    /// counts with what it walks now.
    #[test]
    fn only_the_time_it_walks_its_routes_makes_it_whole() {
        let t = fence();
        let start = Instant::now();
        let player = at(-10.0, 3.0);
        let (mut mobs, id) = one(wounded(at(-10.0, -3.0), start));
        let (_, now) = run(&mut mobs, id, player, start, &t, 400, |e, _, _| {
            e.route.walked_for >= 4.0
        });
        assert!(mobs[&id].route.is_on() && mobs[&id].hp == 20.0);
        // Ten seconds of a stun, too short to have it give up (its clock was
        // put aside a moment ago, for a metre of its route).
        let e = mobs.get_mut(&id).expect("the mob");
        let walked = e.route.walked_for;
        e.apply_cc(crate::world::entity::ActiveCc::new_stun(5.0));
        let (stunned, now) = run(&mut mobs, id, player, now, &t, 90, |_, _, _| false);
        let e = &mobs[&id];
        assert_eq!(stunned.healed, 0, "{stunned:?}");
        assert!(e.is_stunned() && e.hp == 20.0 && e.route.is_on());
        assert_eq!(e.route.walked_for, walked);
        assert!(e.is_evading(now), "held on its route, stunned or not");
        // The rest of its eight seconds, once it walks again.
        let (then, _) = run(&mut mobs, id, player, now, &t, 400, |e, _, _| {
            e.hp == e.max_hp
        });
        assert!((80..=95).contains(&then.ticks), "{then:?}");
        assert_eq!(then.healed, 1);
    }

    /// Rooted, stunned or mezzed in the middle of a route it is held as it
    /// was, whatever keeps it from whoever it is after. The ground that
    /// lies between them need not have stopped it first: its route is its
    /// own word that no walk gets it to them.
    #[test]
    fn rooted_on_its_route_it_is_held_whatever_is_between() {
        use crate::world::entity::ActiveCc;
        // A pond across the middle of the plate, its east shore some way in
        // from the edge, and a post on the near side of it: the post stops
        // the mob, and the pond it has not come to.
        let mut heights = Vec::with_capacity(33 * 33);
        for iz in 0..=32 {
            for ix in 0..=32 {
                let (x, z) = (ix as f32 - 16.0, iz as f32 - 16.0);
                let wet = (-16.0..=8.0).contains(&x) && z.abs() <= 3.0;
                heights.push(if wet { -4.0 } else { 0.0 });
            }
        }
        let t = Terrain::from_heights(32, 1.0, [0.0; 3], -5.0, heights)
            .expect("a ground")
            .with_waters(Arc::new(
                crate::world::water::Waters::new(vec![crate::world::water::Water {
                    name: "the pond".into(),
                    center: [0.0, 0.0],
                    level: -0.2,
                    radius: 40.0,
                }])
                .expect("a water"),
            ))
            .with_obstacles(Arc::new(
                Obstacles::from_prisms(&[Prism::rect(-8.1, -9.0, -7.9, -8.8, -1.0, 3.0)])
                    .expect("a good prism"),
            ));
        let (routes, _) = make::make(&t, &|_, _| true, None, 2, &|_| {});
        let t = t.with_routes(Arc::new(routes));
        let player = at(-8.0, 6.0);
        for cc in [ActiveCc::new_root(6.0), ActiveCc::new_stun(6.0)] {
            let start = Instant::now();
            let quick = MobTemplate {
                speed: 4.5,
                ..template()
            };
            let (mut mobs, id) = one(chaser(at(-8.0, -12.0), quick, start));
            // Stopped by the post, it asks; it is rooted once it is past the
            // post, in its second of blows yet.
            let (seen, now) = run(&mut mobs, id, player, start, &t, 200, |e, _, _| {
                e.route.is_on() && e.route.walked_for > 0.6
            });
            let e = mobs.get_mut(&id).expect("the mob");
            assert!(e.route.is_on() && !e.is_evading(now), "{seen:?}");
            // The pond alone keeps it from them by now, and has not stopped
            // it: nothing but its route says that it is kept from them.
            assert!(!e.held_by_ground && !e.cut_off_from(&t, player));
            e.look = None;
            assert!(!e.way_shut(&t, player), "at {:?}", e.pos);
            assert!(e.kept_from(&t, player));
            e.apply_cc(cc);
            let (mut open, mut now) = (0, now);
            for _ in 0..100 {
                now += TICK;
                let _ = tick(&mut mobs, player, now, &t);
                open += u32::from(!mobs[&id].is_evading(now));
            }
            assert!(open <= 20, "open for {open} ticks, held where it stands");
        }
    }

    /// A way shorter than that heals nothing.
    #[test]
    fn a_way_shorter_than_that_heals_nothing() {
        let t = upstairs();
        t.obstacles().set_open(0, true);
        let start = Instant::now();
        let (mut mobs, id) = one(wounded(at(6.0, 6.0), start));
        let (seen, _) = run(&mut mobs, id, on_the_deck(), start, &t, 600, |_, hit, _| {
            hit
        });
        let e = &mobs[&id];
        assert_eq!((seen.hits, seen.healed), (1, 0), "{seen:?}");
        assert!(seen.on_route > 20 && seen.on_route < 150, "{seen:?}");
        assert!(e.hp == 20.0 && e.aggro.len() == 1, "{} hp", e.hp);
    }

    /// A new route does not begin its time again: somebody who keeps moving
    /// behind the wall keeps it walking, asked after again each time, and has
    /// it whole when it would have been; and again as long after that.
    #[test]
    fn a_new_route_does_not_begin_its_time_again() {
        let t = fence();
        let start = Instant::now();
        let (mut mobs, id) = one(wounded(at(-10.0, -3.0), start));
        let (mut now, mut healed_at, mut asked, mut first_on) = (start, None, 0, None);
        for k in 0..220u32 {
            // To and fro behind the wall, three metres every second.
            let player = if (k / 20) % 2 == 0 {
                at(-10.0, 3.0)
            } else {
                at(-13.0, 3.0)
            };
            now += TICK;
            let (hit, healed, answered) = tick(&mut mobs, player, now, &t);
            assert!(!hit);
            asked += answered.searches;
            if mobs[&id].route.is_on() {
                first_on.get_or_insert(k);
            }
            if healed {
                assert!(healed_at.is_none(), "healed twice");
                healed_at = Some(k);
            }
        }
        assert!(mobs[&id].route.is_on(), "on its way yet");
        let first_on = first_on.expect("a route");
        assert!(asked >= 8, "asked after again as they moved: {asked}");
        assert_eq!(
            healed_at,
            Some(first_on + 160),
            "eight seconds from its first route"
        );
        assert_eq!(mobs[&id].hp, mobs[&id].max_hp);
    }
}
