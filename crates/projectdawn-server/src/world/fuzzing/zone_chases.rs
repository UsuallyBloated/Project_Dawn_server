//! The other half of the evade rule, held on the real zone: a mob that can get
//! to somebody is open to them on the way.
//!
//! The keep-away soak (`keep_away.rs`) says what a place out of a mob's reach is
//! worth. A rule that made every mob evade would pass it. Here a mob is set
//! down anywhere on the zone's own walkable ground, among its own rocks, trees
//! and walls, on somebody ten to twenty-eight metres off who stands (an archer,
//! a caster) or runs and then stands, or on two of them who draw it off each
//! other (a fight like any other), and what is counted is how often it gets
//! there and how much of the way it cannot be hit.
use super::mobs::template;
use super::*;
use crate::world::entity::{route, EnemyState, Entity};
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::collections::HashMap;

/// What the people a mob is set on do.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Stands,
    /// For twenty seconds, a second at a time, more or less away from it, and
    /// then she stands.
    Runs,
    /// Two of them stand, and for twenty seconds the one it is not after draws
    /// it off the other every second or three, wherever it has got to.
    TakeTurns,
}

/// The ticks the running and the turns go on for.
const BUSY: u32 = 400;

#[derive(Default, Debug)]
struct Sum {
    chases: u32,
    reached: u32,
    gave_up: u32,
    /// Ticks the mob and whoever it was after could see each other, of the
    /// chases in which it got there, and those of them it spent evading.
    in_sight: u64,
    evading: u64,
    /// The time those took, all told.
    ticks: u64,
    /// The same two of the chases it gave up or ran out of time in, which a
    /// share of the others alone says nothing about.
    lost_in_sight: u64,
    lost_evading: u64,
    /// The chases it was on a route in.
    routed: u32,
}

impl Sum {
    fn reached_share(&self) -> f64 {
        f64::from(self.reached) / f64::from(self.chases.max(1))
    }

    fn evading_share(&self) -> f64 {
        self.evading as f64 / self.in_sight.max(1) as f64
    }

    fn lost_evading_share(&self) -> f64 {
        self.lost_evading as f64 / self.lost_in_sight.max(1) as f64
    }

    fn add(&mut self, c: Chase) {
        self.chases += 1;
        self.gave_up += u32::from(c.gave_up);
        self.routed += u32::from(c.on_route > 0);
        if c.there {
            self.reached += 1;
            self.ticks += u64::from(c.ticks);
            self.in_sight += c.in_sight;
            self.evading += c.evading;
        } else {
            self.lost_in_sight += c.in_sight;
            self.lost_evading += c.evading;
        }
    }
}

/// How one chase went.
#[derive(Default, Clone, Copy)]
struct Chase {
    there: bool,
    gave_up: bool,
    ticks: u32,
    in_sight: u64,
    evading: u64,
    /// The ticks it was on a route in.
    on_route: u64,
}

/// A mob at `from`, `speed` metres a second, after `people` (one of them, or
/// two who take turns), until it is there, gives up or a minute has passed.
fn chase(
    terrain: &Terrain,
    ok: &dyn Fn(f32, f32) -> bool,
    from: Vec3f,
    speed: f32,
    people: &[Vec3f],
    act: Act,
    dice: &mut StdRng,
) -> Chase {
    let start = Instant::now();
    let mut at: Vec<(u64, Vec3f)> = (1u64..).zip(people.iter().copied()).collect();
    let mut mob = Entity::from_spawn(0, from, template(speed, 10.0), start);
    for (id, _) in &at {
        mob.threat.insert(*id, 10.0);
    }
    mob.target = Some(1);
    mob.transition(EnemyState::Chase, start);
    let id = mob.id;
    let mut mobs = HashMap::from([(id, mob)]);
    let mut c = Chase::default();
    let mut heading = (people[0].z - from.z).atan2(people[0].x - from.x);
    let mut turn_in = 0u32;
    for tick in 0..1_200u32 {
        let now = start + TICK_DT * (tick + 1);
        let busy = tick < BUSY;
        let Some(mob) = mobs.get_mut(&id) else {
            return c;
        };
        if act == Act::Runs && busy {
            let her = &mut at[0].1;
            if tick % 20 == 0 {
                let away = (her.z - mob.pos.z).atan2(her.x - mob.pos.x);
                heading = away + dice.gen_range(-1.2..1.2f32);
            }
            let (nx, nz) = (her.x + heading.cos() * 0.25, her.z + heading.sin() * 0.25);
            if ok(nx, nz) {
                *her = Vec3f {
                    x: nx,
                    y: terrain.ground(nx, nz),
                    z: nz,
                };
            } else {
                heading += dice.gen_range(0.8..2.4f32);
            }
        }
        if act == Act::TakeTurns && busy {
            if turn_in == 0 {
                turn_in = dice.gen_range(20..=60);
                if tick > 0 {
                    let most = mob.threat.values().copied().fold(0.0f32, f32::max);
                    let other = if mob.target == Some(1) { 2 } else { 1 };
                    mob.threat.insert(other, most * 1.5 + 1.0);
                }
            }
            turn_in -= 1;
        }
        let _ = mob.tick_ai(&at, &[], &[], TICK_DT.as_secs_f32(), now, terrain);
        match mob.state {
            EnemyState::Attack if act != Act::TakeTurns || !busy => {
                (c.there, c.ticks) = (true, tick);
                return c;
            }
            EnemyState::Attack | EnemyState::Chase => {}
            _ => {
                c.gave_up = true;
                return c;
            }
        }
        c.on_route += u64::from(mob.route.is_on());
        let after = at.iter().find(|p| mob.target == Some(p.0));
        if after.is_some_and(|p| terrain.can_see(mob.pos, p.1)) {
            c.in_sight += 1;
            c.evading += u64::from(mob.is_evading(now));
        }
        // The tick's answers, where the ground has a route map (none, and
        // nothing asked, where it has not).
        route::answer_all(&mut mobs, &at, terrain, now);
    }
    c
}

/// A mob that can walk to somebody gets there, and is open nearly all the way.
/// (Over some thousands of pairs it gets to as many as it did under the rule
/// before 2026-12-22's: somebody standing, 99 in 100 in the open and 95 among
/// solids. What changed is the share of the way it evades among solids: one
/// tick in 100 after somebody standing, one in 150 after somebody running and
/// one in 65 between two who take turns, where it was one in 240, 280 and 210;
/// in the open next to none, before and after.) More on request:
/// `PD_ZONE_CHASES=4000 cargo test --release a_mob_that_can_walk -- --nocapture`.
#[test]
fn a_mob_that_can_walk_to_somebody_is_open_on_the_way() {
    let sums = chases(&zone());
    assert!(sums.iter().flatten().all(|s| s.routed == 0), "{sums:?}");
    open_on_the_way(&sums);
}

/// And so it is with the zone's own route map, as a running server has it: a
/// route is for one that its own walk does not get there, and it gets to no
/// fewer for having one. More on request, as above (`with_the_zones_map`).
#[test]
fn a_mob_that_can_walk_to_somebody_is_open_on_the_way_with_the_zones_map() {
    let (terrain, handed) = crate::world::routes::file::handed(zone());
    assert!(terrain.routes().is_some(), "{handed:?}");
    let sums = chases(&terrain);
    assert!(sums.iter().flatten().any(|s| s.routed > 0), "{sums:?}");
    open_on_the_way(&sums);
}

/// The zone's own ground, with everything that stands on it.
fn zone() -> Terrain {
    crate::world::terrain::compiled()
        .clone()
        .with_obstacles(crate::world::obstacles::compiled().clone())
}

/// Each of `ACTS` in the open and among solids.
const ACTS: [Act; 3] = [Act::Stands, Act::Runs, Act::TakeTurns];

/// The chases, and how they went.
fn chases(terrain: &Terrain) -> [[Sum; 2]; 3] {
    let map =
        crate::world::roam_map::RoamMap::build_from(terrain, &crate::world::roam::SETTLEMENTS);
    let mut rng = StdRng::seed_from_u64(20261222);
    let on = |x: f32, z: f32| Vec3f {
        x,
        y: terrain.ground(x, z),
        z,
    };
    let ok = |x: f32, z: f32| {
        map.roamable(x, z)
            && terrain.float_height(x, z).is_none()
            && terrain.obstacles().is_free_at(
                P2::new(x, z),
                BODY_RADIUS,
                Span::on_foot(terrain.ground(x, z)),
            )
    };
    let pairs = std::env::var("PD_ZONE_CHASES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(400, |asked| asked.max(400));
    let mut sums: [[Sum; 2]; 3] = Default::default();
    let mut done = 0;
    while done < pairs {
        let (x, z) = (
            rng.gen_range(-1900.0..1900.0f32),
            rng.gen_range(-1900.0..1900.0f32),
        );
        // The zone's own mobs run at 1.8 to 4.5 m/s.
        let speed = [1.8f32, 2.4, 3.2, 3.6, 4.2, 4.5][rng.gen_range(0..6)];
        let far = rng.gen_range(10.0..28.0f32);
        let toward = rng.gen_range(0.0..std::f32::consts::TAU);
        let (px, pz) = (x + toward.cos() * far, z + toward.sin() * far);
        let seed: u64 = rng.gen();
        if !ok(x, z) || !ok(px, pz) {
            continue;
        }
        done += 1;
        let (from, her) = (on(x, z), on(px, pz));
        let run = |people: &[Vec3f], act: Act, dice: &mut StdRng| {
            chase(terrain, &ok, from, speed, people, act, dice)
        };
        let among = usize::from(among_solids(terrain, (x + px) * 0.5, (z + pz) * 0.5));
        let mut dice = StdRng::seed_from_u64(seed);
        let to_her = run(&[her], Act::Stands, &mut dice);
        sums[0][among].add(to_her);
        let mut dice = StdRng::seed_from_u64(seed);
        sums[1][among].add(run(&[her], Act::Runs, &mut dice));
        // And him, as far off on another side, when it can walk to them both.
        let him = (0..20).find_map(|_| {
            let (far, toward) = (
                dice.gen_range(10.0..28.0f32),
                dice.gen_range(0.0..std::f32::consts::TAU),
            );
            let (hx, hz) = (x + toward.cos() * far, z + toward.sin() * far);
            ok(hx, hz).then(|| on(hx, hz))
        });
        if let Some(him) = him.filter(|_| to_her.there) {
            if run(&[him], Act::Stands, &mut dice).there {
                let among = among.max(usize::from(among_solids(
                    terrain,
                    (x + him.x) * 0.5,
                    (z + him.z) * 0.5,
                )));
                sums[2][among].add(run(&[her, him], Act::TakeTurns, &mut dice));
            }
        }
    }
    for (act, two) in ACTS.iter().zip(&sums) {
        for (place, s) in ["in the open", "among solids"].iter().zip(two) {
            println!(
                "{act:?}, {place}: {} chases, it got there in {:.1}%, gave up {:.1}%; evading \
                 {:.2}% of the ticks in sight of those ({:.2}% of the others), {:.1} s on the way, \
                 on a route in {}",
                s.chases,
                100.0 * s.reached_share(),
                100.0 * f64::from(s.gave_up) / f64::from(s.chases.max(1)),
                100.0 * s.evading_share(),
                100.0 * s.lost_evading_share(),
                s.ticks as f64 * 0.05 / f64::from(s.reached.max(1)),
                s.routed,
            );
        }
    }
    sums
}

/// What the evade rule asks of them (above).
fn open_on_the_way(sums: &[[Sum; 2]; 3]) {
    let [[open, among], [open_running, among_running], [open_turns, among_turns]] = sums;
    assert!(
        open.chases > 150
            && among.chases > 60
            && open_turns.chases > 120
            && among_turns.chases > 40,
        "{} pairs in the open and {} among solids, {} and {} with two of them",
        open.chases,
        among.chases,
        open_turns.chases,
        among_turns.chases,
    );
    // Somebody standing: it gets there, and a blow lands nearly all the way.
    // (By the few it does not get to it is held as by anybody out of its
    // reach.)
    assert!(open.reached_share() > 0.95, "{open:?}");
    assert!(among.reached_share() > 0.85, "{among:?}");
    assert!(open.evading_share() < 0.005, "{open:?}");
    assert!(among.evading_share() < 0.02, "{among:?}");
    // Somebody running draws it round things, and it is held more; and one it
    // loses is one it may be struck by all the same, on the way.
    assert!(open_running.reached_share() > 0.5, "{open_running:?}");
    assert!(among_running.reached_share() > 0.4, "{among_running:?}");
    assert!(open_running.evading_share() < 0.01, "{open_running:?}");
    assert!(among_running.evading_share() < 0.03, "{among_running:?}");
    assert!(open_running.lost_evading_share() < 0.03, "{open_running:?}");
    assert!(
        among_running.lost_evading_share() < 0.10,
        "{among_running:?}"
    );
    // Two of them it can walk to: what drew it off the one is nothing to the
    // other, and it gets to one of them when they leave off.
    assert!(open_turns.reached_share() > 0.95, "{open_turns:?}");
    assert!(among_turns.reached_share() > 0.85, "{among_turns:?}");
    assert!(open_turns.evading_share() < 0.01, "{open_turns:?}");
    assert!(among_turns.evading_share() < 0.04, "{among_turns:?}");
}

/// On the zone's own raised floors, its quays and piers and bridges, terraces
/// and steps, a mob is as open to people who are up there with it as it is on
/// the ground: between two of them, with nothing in between, it never evades,
/// however they draw it to and fro. (The way to them was looked at from the
/// bare ground, metres under the harbour's quay: it stood there evading for as
/// long as they took turns; the review of 2026-12-23.) A floor has one of three
/// paces, in turn; all three on request, with `PD_ZONE_CHASES`.
#[test]
fn a_mob_on_a_floor_of_the_zone_is_open_to_those_on_it() {
    let terrain = crate::world::terrain::compiled()
        .clone()
        .with_obstacles(crate::world::obstacles::compiled().clone());
    let solids = terrain.obstacles();
    let reach =
        Entity::from_spawn(0, Vec3f::ZERO, template(3.2, 10.0), Instant::now()).melee_range();
    const PACES: [(u32, f32); 3] = [(8, 1.8), (15, 3.2), (30, 4.5)];
    let all = std::env::var("PD_ZONE_CHASES").is_ok();
    let (mut floors, mut raised, mut wrong) = (0, 0, Vec::new());
    for floor in (0..solids.len()).filter_map(|i| solids.prism(i)) {
        if floor.flags & FLAG_STAND == 0 {
            continue;
        }
        // Its middle, and as far out of that as it goes to either side.
        let n = floor.corners.len() as f32;
        let middle = floor.corners.iter().fold(P2::new(0.0, 0.0), |sum, c| {
            P2::new(sum.x + c.x / n, sum.z + c.z / n)
        });
        let off = |c: &P2| middle.dist_to(*c);
        let Some(far) = floor
            .corners
            .iter()
            .max_by(|a, b| off(a).total_cmp(&off(b)))
        else {
            continue;
        };
        if off(far) < 4.0 {
            continue;
        }
        let on = |share: f32| Vec3f {
            x: middle.x + (far.x - middle.x) * share,
            y: floor.top,
            z: middle.z + (far.z - middle.z) * share,
        };
        let (mob_at, people) = (on(0.0), [on(0.8), on(-0.8)]);
        // The floor they stand on, and nothing between.
        let stands = |p: Vec3f| {
            (terrain.support(p.x, p.z, p.y, 0.0) - p.y).abs() < 1e-3
                && solids.is_free_at(P2::of(p), BODY_RADIUS, Span::on_foot(p.y))
        };
        let clear = people.iter().all(|&at| {
            stands(at)
                && solids.run_clear_at(
                    P2::of(mob_at),
                    P2::of(at),
                    BODY_RADIUS,
                    Span::on_foot(floor.top),
                )
                && (0..=40).all(|k| {
                    let s = 0.8 * k as f32 / 40.0;
                    stands(on(if at.x == people[0].x && at.z == people[0].z {
                        s
                    } else {
                        -s
                    }))
                })
        });
        if !stands(mob_at) || !clear || people[0].distance_to(mob_at) <= reach {
            continue;
        }
        floors += 1;
        raised += u32::from(floor.top > terrain.ground(mob_at.x, mob_at.z) + 1.0);
        for (k, (every, speed)) in PACES.into_iter().enumerate() {
            if !all && k != floors % PACES.len() {
                continue;
            }
            let start = Instant::now();
            let mut mob = Entity::from_spawn(0, mob_at, template(speed, 10.0), start);
            mob.threat.insert(1, 10.0);
            mob.threat.insert(2, 5.0);
            mob.target = Some(1);
            mob.transition(EnemyState::Chase, start);
            let at = [(1u64, people[0]), (2, people[1])];
            let mut evading = 0;
            for tick in 1..=200u32 {
                let now = start + TICK_DT * tick;
                let _ = mob.tick_ai(&at, &[], &[], TICK_DT.as_secs_f32(), now, &terrain);
                evading += u32::from(mob.is_evading(now));
                if tick % every == 0 {
                    let most = mob.threat.values().copied().fold(0.0f32, f32::max);
                    let other = if mob.target == Some(1) { 2 } else { 1 };
                    mob.threat.insert(other, most * 1.5);
                }
            }
            if evading > 0 {
                wrong.push(format!(
                    "at {mob_at:?} between {people:?}, a turn every {every} ticks at {speed} m/s: \
                     evading for {evading} of 200 ticks"
                ));
            }
        }
    }
    println!("{floors} floors, {raised} of them a metre and more over the ground");
    assert!(
        floors > 100 && raised > 30,
        "{floors} floors, {raised} raised"
    );
    assert!(
        wrong.is_empty(),
        "{} of them:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(12)].join("\n")
    );
}

/// The ticks a mob has to run up to what holds it, and to use its second there.
const SETTLED: u32 = 300;

/// How long two people have a mob in the open that can get to neither of them:
/// the ticks after the first `SETTLED` of a minute and a half in which a blow
/// of theirs lands. The one it is not after draws it off the other every
/// `every` ticks. None, when it swung at one of them.
///
/// With `fair` it is asked every second or so, and at every tick that would
/// count, whether the mob could have walked to one of them from where it had
/// got to: none either, where it could, since theirs is a fight like any other.
/// (Every second alone missed a mob that came by such a spot for five ticks in
/// two hundred, and was open there for two of them.)
fn between_two(
    terrain: &Terrain,
    from: Vec3f,
    speed: f32,
    people: [Vec3f; 2],
    every: u32,
    fair: bool,
) -> u32 {
    // The furthest off anybody strikes from: a spell.
    const SPELLS_REACH: f32 = 30.0;
    let start = Instant::now();
    let at = [(1u64, people[0]), (2, people[1])];
    let mut mob = Entity::from_spawn(0, from, template(speed, 10.0), start);
    for (id, _) in &at {
        mob.threat.insert(*id, 10.0);
    }
    mob.target = Some(1);
    mob.transition(EnemyState::Chase, start);
    let mut open = 0;
    for tick in 1..=1_800u32 {
        let now = start + TICK_DT * tick;
        let events = mob.tick_ai(&at, &[], &[], TICK_DT.as_secs_f32(), now, terrain);
        if events.hit.is_some()
            || (fair
                && tick % 25 == 0
                && people.iter().any(|&p| gets_to(terrain, mob.pos, speed, p)))
        {
            return 0;
        }
        if !matches!(mob.state, EnemyState::Chase | EnemyState::Attack) {
            break;
        }
        if !mob.is_evading(now) {
            let near = |p: &Vec3f| p.distance_to(mob.pos) <= SPELLS_REACH;
            let counts = tick > SETTLED && people.iter().any(near);
            if counts && fair && people.iter().any(|&p| gets_to(terrain, mob.pos, speed, p)) {
                return 0;
            }
            open += u32::from(counts);
            for (id, _) in &at {
                mob.resent(*id, 10.0);
                *mob.aggro.entry(*id).or_insert(0.0) += 10.0;
            }
        }
        if tick % every == 0 {
            let most = mob.threat.values().copied().fold(0.0f32, f32::max);
            let other = if mob.target == Some(1) { 2 } else { 1 };
            mob.threat.insert(other, most * 1.5 + 1.0);
        }
    }
    open
}

/// Whether a mob sent from `from` after somebody who stands at `to` gets there.
fn gets_to(terrain: &Terrain, from: Vec3f, speed: f32, to: Vec3f) -> bool {
    let mut dice = StdRng::seed_from_u64(0);
    chase(
        terrain,
        &|_, _| true,
        from,
        speed,
        &[to],
        Act::Stands,
        &mut dice,
    )
    .there
}

/// On the zone's own ground, among its rocks and woods and walls, two people a
/// mob gets to neither of have a second of blows of it and no more, wherever
/// they stand and however they take turns.
///
/// (There were places all over the zone where they had it for as long as they
/// liked: one of them on the ground, where the mob slid round a rock into a
/// nook or to the edge of a cliff, and one on top of another rock. It looked
/// for its way in lanes beside the line, and one of those led round the rock's
/// other side. In 144,814 fights beside the zone's rocks there were 186 like
/// that; 2026-12-23.) More on request: `PD_ZONE_FARMS=2000 cargo test --release
/// two_people_out_of_reach -- --nocapture`, in other places than every day's
/// with `PD_SOAK_SEED=7`.
#[test]
fn two_people_out_of_reach_have_one_second_of_a_mob() {
    /// What may be left of its second by then, in ticks.
    const LEFT: u32 = 10;
    /// The places looked for round a mob, two of which make a fight.
    const PLACES: usize = 5;
    let terrain = crate::world::terrain::compiled()
        .clone()
        .with_obstacles(crate::world::obstacles::compiled().clone());
    let solids = terrain.obstacles();
    let map =
        crate::world::roam_map::RoamMap::build_from(&terrain, &crate::world::roam::SETTLEMENTS);
    let asked = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let homes = asked("PD_ZONE_FARMS").map_or(15, |n| n.max(15));
    let mut rng = StdRng::seed_from_u64(asked("PD_SOAK_SEED").unwrap_or(20261223));
    let (mut fights, mut fair, mut longest, mut wrong) = (0u32, 0u32, 0u32, Vec::new());
    let mut fight = |from: Vec3f, speed: f32, people: [Vec3f; 2], every: u32| {
        let mut open = between_two(&terrain, from, speed, people, every, false);
        if open > LEFT {
            open = between_two(&terrain, from, speed, people, every, true);
            fair += u32::from(open == 0);
        }
        if open > LEFT {
            wrong.push(format!(
                "a mob from {from:?} at {speed} m/s, after {people:?} in turn, {every} ticks \
                 each: open for {open} ticks after the first {SETTLED}"
            ));
        }
        fights += 1;
        longest = longest.max(open);
        (fights, fair, longest, wrong.len())
    };
    let v = |x: f32, y: f32, z: f32| Vec3f { x, y, z };
    // The place the mob was in the open for the longest, 2026-12-23: all of
    // the minute and a half.
    let (on_the_rock, behind_it) = (
        v(-495.227, 134.858, -1066.378),
        v(-478.628, 122.52, -1082.023),
    );
    let _ = fight(
        v(-486.011, 123.567, -1074.95),
        2.4,
        [on_the_rock, behind_it],
        45,
    );
    let mut looked = 0;
    while looked < homes {
        let (x, z) = (
            rng.gen_range(-1900.0..1900.0f32),
            rng.gen_range(-1900.0..1900.0f32),
        );
        let from = v(x, terrain.ground(x, z), z);
        let free = |p: Vec3f| solids.is_free_at(P2::of(p), BODY_RADIUS, Span::on_foot(p.y));
        if !map.roamable(x, z)
            || terrain.float_height(x, z).is_some()
            || !free(from)
            || !among_solids(&terrain, x, z)
        {
            continue;
        }
        looked += 1;
        let speed = [1.8f32, 2.4, 3.2, 3.6, 4.2, 4.5][rng.gen_range(0..6)];
        // Places it does not get to: on the ground, on what stands there, or
        // afloat.
        let mut away: Vec<Vec3f> = Vec::new();
        for _ in 0..40 {
            let far = rng.gen_range(3.0..22.0f32);
            let toward = rng.gen_range(0.0..std::f32::consts::TAU);
            let (px, pz) = (x + toward.cos() * far, z + toward.sin() * far);
            let ground = terrain.ground(px, pz);
            let y = solids
                .stand_top(P2::new(px, pz), ground + 12.0)
                .filter(|_| rng.gen_bool(0.5))
                .map_or(ground, |top| top.max(ground));
            let to = v(px, terrain.float_height(px, pz).map_or(y, |f| f.max(y)), pz);
            if terrain.on_plate(px, pz) && free(to) && !gets_to(&terrain, from, speed, to) {
                away.push(to);
            }
            if away.len() == PLACES {
                break;
            }
        }
        for (i, &one) in away.iter().enumerate() {
            for (k, &other) in away.iter().enumerate() {
                let every = [10u32, 20, 30, 45, 70, 110][rng.gen_range(0..6)];
                if i != k {
                    let so_far = fight(from, speed, [one, other], every);
                    if so_far.0 % 10_000 == 0 {
                        println!("(fights, fair, longest, wrong) so far: {so_far:?}");
                    }
                }
            }
        }
    }
    println!(
        "{homes} mobs, {fights} fights, {fair} of them like any other; open for {longest} ticks \
         at the longest after the first {SETTLED}"
    );
    assert!(fights > 30, "{fights} fights");
    assert!(
        wrong.is_empty(),
        "{} of {fights}:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(12)].join("\n")
    );
}

/// Whether there are solids to go round within twelve metres of a point: six
/// or more of the spots a metre and a half apart there have no room to stand.
fn among_solids(terrain: &Terrain, x: f32, z: f32) -> bool {
    let mut blocked = 0;
    for i in -8..=8 {
        for k in -8..=8 {
            let (qx, qz) = (x + i as f32 * 1.5, z + k as f32 * 1.5);
            let feet = Span::on_foot(terrain.ground(qx, qz));
            blocked += usize::from(!terrain.obstacles().is_free_at(
                P2::new(qx, qz),
                BODY_RADIUS,
                feet,
            ));
        }
    }
    blocked >= 6
}
