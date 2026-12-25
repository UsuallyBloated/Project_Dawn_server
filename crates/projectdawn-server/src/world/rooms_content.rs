//! Coldrun's rooms held to a body that walks (the client repo's
//! docs/design/interiors_and_doors.md): from the arrival point through the
//! streets, the doors and up the stairs to every room, landing, fighting top
//! and stretch of wall the builder names, by the real movement step on the
//! compiled ground among the compiled solids, and back to the arrival point,
//! never off a floor. The whole walk along the town's walls is one way, and
//! every door is worked from both its sides, so nobody is ever shut in.
//!
//! The list of rooms is `data/town_rooms.txt`, which the client's exporter
//! writes beside `obstacles.bin`. The builder has a check of its own (the
//! client's tools/blender/walk_check.py), on a grid and by a copy of the
//! rule, for speed; this is the proof, by the rule itself on the shipped file.

use super::connection::{PerConnection, Vec3f};
use super::doors::{can_touch, within_reach};
use super::fall;
use super::obstacles::{compiled, compiled_doors_open, Obstacles, Span, BODY_RADIUS, P2};
use super::obstacles_content::{walk_tree, walks_home, Cell, WALK_CELL};
use super::terrain::{self, Terrain};
use super::tick::run_body_step;
use super::{RUN_SPEED, STARTER_SPAWN, TICK_DT};
use renet::RenetServer;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const ROOMS: &str = include_str!("../../data/town_rooms.txt");
/// The searches tried for a building, each for what the one before it did not
/// come to: how far round it they look (its steps, its yard door, the street
/// before it; the boardwalks to a house on stilts), how close two places a
/// body stands are one place to them, and in how many directions they step.
const SEARCHES: [(f32, f32, usize); 5] = [
    (3.2, 0.25, 4),
    (3.2, 0.16, 4),
    (3.2, 0.15, 8),
    (14.0, 0.25, 4),
    (30.0, 0.25, 4),
];
/// How far round the lot of them the streets' search looks (the road up to
/// the keep swings wide of the line to it).
const STREETS: f32 = 60.0;
/// Two places further apart than this in height are never one place.
const APART_UP: f32 = 0.25;
/// How near a named point a body must come.
const AT: f32 = 0.35;
const AT_UP: f32 = 0.3;
/// The pieces of the town's wall, in order along it from the harbour round to
/// the harbour.
const WALL: [&str; 13] = [
    "tower_sea_west",
    "shore_gate",
    "tower_bank1_west",
    "tower_bank2_west",
    "tower_corner_west",
    "keep_postern",
    "tower_axis",
    "tower_corner_east",
    "charter_gate",
    "tower_bank2_east",
    "tower_bank1_east",
    "water_gate",
    "tower_sea_east",
];

struct Building {
    name: String,
    lo: P2,
    hi: P2,
    spots: Vec<(String, Vec3f)>,
}

fn buildings() -> Vec<Building> {
    let mut out: Vec<Building> = Vec::new();
    let mut stamp = "";
    for line in ROOMS.lines().filter(|l| !l.starts_with('#')) {
        let (kind, rest) = line.split_once(' ').expect("a kind and the rest");
        let numbers = |s: &str, n: usize| -> Vec<f32> {
            s.split(' ')
                .take(n)
                .map(|v| v.parse().expect("a number"))
                .collect()
        };
        match kind {
            "obstacles" => stamp = rest,
            "building" => {
                let (name, r) = rest.split_once(' ').expect("a name and a box");
                let r = numbers(r, 4);
                out.push(Building {
                    name: name.into(),
                    lo: P2::new(r[0], r[1]),
                    hi: P2::new(r[2], r[3]),
                    spots: Vec::new(),
                });
            }
            "spot" => {
                let p = numbers(rest, 3);
                let what = rest.splitn(4, ' ').nth(3).expect("what it is");
                out.last_mut().expect("a building first").spots.push((
                    what.into(),
                    Vec3f {
                        x: p[0],
                        y: p[1],
                        z: p[2],
                    },
                ));
            }
            other => panic!("town_rooms.txt has a line of no kind: {other}"),
        }
    }
    assert_eq!(
        stamp,
        compiled().hash_hex(),
        "town_rooms.txt goes with another obstacles.bin: run the client's tools/export_obstacles.gd"
    );
    out
}

/// A body the real step moves, one tick at a time from wherever it is put.
struct Walker<'a> {
    t: &'a Terrain,
    server: RenetServer,
    conn: PerConnection,
    now: Instant,
}

impl<'a> Walker<'a> {
    fn new(t: &'a Terrain) -> Self {
        let mut server = RenetServer::new(crate::world::connection_config());
        server.add_connection(1);
        let now = Instant::now();
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
        conn.ready = true;
        conn.in_world = true;
        Walker {
            t,
            server,
            conn,
            now,
        }
    }

    /// Where a tick heading `dir` (at most 1 long) takes a body standing at
    /// `from`; None when it ends in the air or in the water.
    fn step(&mut self, from: Vec3f, dir: P2) -> Option<Vec3f> {
        self.conn.pos = from;
        self.conn.vertical = Default::default();
        self.conn.swimming = false;
        self.conn.latest_direction = Vec3f {
            x: dir.x,
            y: 0.0,
            z: dir.z,
        };
        self.conn.last_move_received = Some(self.now);
        run_body_step(
            &mut self.server,
            1,
            &mut self.conn,
            self.t,
            self.now,
            TICK_DT.as_secs_f32(),
        );
        (!self.conn.vertical.airborne && !self.conn.swimming).then_some(self.conn.pos)
    }

    /// Where a body standing at `from` next stands that heads `dir`, after a
    /// jump or without one, and keeps to it until it is down again; None when
    /// it comes down in the water. `on_the_way` sees where it is every tick.
    fn bound(
        &mut self,
        from: Vec3f,
        dir: P2,
        jump: bool,
        mut on_the_way: impl FnMut(Vec3f),
    ) -> Option<Vec3f> {
        self.conn.pos = from;
        self.conn.vertical = Default::default();
        self.conn.swimming = false;
        self.conn.hp = self.conn.max_hp;
        self.conn.jump_wanted = jump;
        self.conn.latest_direction = Vec3f {
            x: dir.x,
            y: 0.0,
            z: dir.z,
        };
        loop {
            self.conn.last_move_received = Some(self.now);
            run_body_step(
                &mut self.server,
                1,
                &mut self.conn,
                self.t,
                self.now,
                TICK_DT.as_secs_f32(),
            );
            on_the_way(self.conn.pos);
            if self.conn.swimming {
                return None;
            }
            if !self.conn.vertical.airborne {
                return Some(self.conn.pos);
            }
        }
    }

    /// Walks from `from` through each of `way` in turn. Err: where it stuck.
    fn along(&mut self, from: Vec3f, way: impl Iterator<Item = Vec3f>) -> Result<Vec3f, Vec3f> {
        let tick = RUN_SPEED * TICK_DT.as_secs_f32();
        let mut at = from;
        for next in way {
            let (mut nearest, mut idle) = (f32::INFINITY, 0);
            loop {
                let left = at.xz_distance_to(next);
                if left < 0.1 {
                    break;
                }
                if left < nearest - 0.005 {
                    (nearest, idle) = (left, 0);
                } else {
                    idle += 1;
                    if idle > 12 {
                        return Err(at);
                    }
                }
                let k = 1.0 / left.max(tick);
                let dir = P2::new((next.x - at.x) * k, (next.z - at.z) * k);
                at = self.step(at, dir).ok_or(at)?;
            }
        }
        Ok(at)
    }
}

/// Every place a body gets to from `seeds` by whole ticks of the real step
/// while `inside` holds, each with the place it came from.
struct Reach {
    at: Vec<Vec3f>,
    came: Vec<usize>,
}

const SEED: usize = usize::MAX;

impl Reach {
    fn from(
        w: &mut Walker,
        seeds: &[Vec3f],
        inside: impl Fn(Vec3f) -> bool,
        apart: f32,
        ways: usize,
    ) -> Self {
        let key = |p: Vec3f| {
            (
                (p.x / apart).floor() as i32,
                (p.z / apart).floor() as i32,
                (p.y / APART_UP).round() as i32,
            )
        };
        let mut out = Reach {
            at: Vec::new(),
            came: Vec::new(),
        };
        let mut seen: HashSet<(i32, i32, i32)> = HashSet::new();
        let mut queue = VecDeque::new();
        for &s in seeds {
            if seen.insert(key(s)) {
                queue.push_back(out.at.len());
                out.at.push(s);
                out.came.push(SEED);
            }
        }
        let d = std::f32::consts::FRAC_1_SQRT_2;
        let dirs = [
            (1.0, 0.0),
            (-1.0, 0.0),
            (0.0, 1.0),
            (0.0, -1.0),
            (d, d),
            (d, -d),
            (-d, d),
            (-d, -d),
        ];
        while let Some(i) = queue.pop_front() {
            for &(x, z) in &dirs[..ways] {
                let Some(p) = w.step(out.at[i], P2::new(x, z)) else {
                    continue;
                };
                if !inside(p) || !seen.insert(key(p)) {
                    continue;
                }
                queue.push_back(out.at.len());
                out.at.push(p);
                out.came.push(i);
            }
        }
        out
    }

    /// The place reached nearest `spot`, if one is at it.
    fn nearest(&self, spot: Vec3f) -> Option<usize> {
        (0..self.at.len())
            .filter(|&i| (self.at[i].y - spot.y).abs() <= AT_UP)
            .map(|i| (i, self.at[i].xz_distance_to(spot)))
            .filter(|&(_, d)| d <= AT)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// The places a body came through to `i`, last first, to the seed.
    fn back_from(&self, i: usize) -> impl Iterator<Item = Vec3f> + '_ {
        std::iter::successors(Some(i), |&k| (self.came[k] != SEED).then_some(self.came[k]))
            .skip(1)
            .map(|k| self.at[k])
    }
}

/// Runs `job` for each of 0..n over the machine's cores and gathers what they
/// find wrong. One such run at a time (`world::every_core`).
pub(super) fn over_cores(n: usize, job: impl Fn(usize) -> Vec<String> + Sync) -> Vec<String> {
    let _one_at_a_time = crate::world::every_core();
    let next = AtomicUsize::new(0);
    let bad = Mutex::new(Vec::new());
    let cores = std::thread::available_parallelism().map_or(4, |c| c.get());
    std::thread::scope(|s| {
        for _ in 0..cores.min(n) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                let found = job(i);
                bad.lock().expect("no job panics").extend(found);
            });
        }
    });
    let mut bad = bad.into_inner().expect("no job panics");
    bad.sort();
    bad
}

fn town() -> Terrain {
    terrain::compiled()
        .clone()
        .with_obstacles(compiled_doors_open())
}

/// The town as the server starts it, every door shut.
fn town_shut() -> Terrain {
    terrain::compiled()
        .clone()
        .with_obstacles(Arc::clone(compiled()))
}

/// The cells out of doors a body walks to from the arrival point, among and
/// round all these buildings.
fn streets(t: &Terrain, all: &[Building]) -> HashMap<Cell, (Vec3f, Cell)> {
    let (mut lo, mut hi) = (P2::of(STARTER_SPAWN), P2::of(STARTER_SPAWN));
    for b in all {
        lo = P2::new(lo.x.min(b.lo.x), lo.z.min(b.lo.z));
        hi = P2::new(hi.x.max(b.hi.x), hi.z.max(b.hi.z));
    }
    let window = (
        lo.x - STREETS,
        lo.z - STREETS,
        hi.x + STREETS,
        hi.z + STREETS,
    );
    walk_tree(t, STARTER_SPAWN, window, WALK_CELL)
}

/// Every room of every building, from the arrival point and back; and, on the
/// way, every door tried from both sides of it, shut, with everything else in
/// the town shut too.
#[test]
fn every_room_in_coldrun_is_walked_to_from_the_arrival_point_and_left_again() {
    let t = town();
    let shut = town_shut();
    let all = buildings();
    let spots: usize = all.iter().map(|b| b.spots.len()).sum();
    assert!(
        all.len() >= 75 && spots >= 600,
        "the list is the whole town"
    );

    let streets = streets(&t, &all);
    println!("{} cells of the streets reached", streets.len());

    // Spots a body does not come back from the way it came, but by another.
    let snags = Mutex::new(Vec::new());
    let doors = shut.obstacles().door_count();
    let worked: Vec<[AtomicUsize; 2]> = (0..doors).map(|_| Default::default()).collect();
    let bad = over_cores(all.len(), |n| {
        let b = &all[n];
        let mut w = Walker::new(&t);
        let mut bad = Vec::new();
        let mut home = HashSet::new();
        let mut left: Vec<&(String, Vec3f)> = b.spots.iter().collect();
        for (round, apart, ways) in SEARCHES {
            if left.is_empty() {
                break;
            }
            let inside = |p: Vec3f| {
                p.x >= b.lo.x - round
                    && p.x <= b.hi.x + round
                    && p.z >= b.lo.z - round
                    && p.z <= b.hi.z + round
            };
            // It comes from the street and goes back to it: to where the
            // arrival point is walked home to from.
            let mut near: Vec<_> = streets
                .iter()
                .filter(|&(_, &(p, _))| inside(p))
                .map(|(&k, &(p, _))| (k, p))
                .collect();
            near.sort_by_key(|&(k, _)| k);
            near.retain(|&(k, _)| walks_home(&t, &streets, k, &mut home));
            let seeds: Vec<Vec3f> = near.into_iter().map(|(_, p)| p).collect();
            let reach = Reach::from(&mut w, &seeds, inside, apart, ways);
            left.retain(|(what, spot)| {
                let Some(i) = reach.nearest(*spot) else {
                    return true;
                };
                let here = reach.at[i];
                if let Err(p) = w.along(here, reach.back_from(i)) {
                    let back = Reach::from(&mut w, &[here], inside, apart, ways);
                    if seeds.iter().any(|&s| back.nearest(s).is_some()) {
                        let said = format!("{}: {what}, past {p:?}", b.name);
                        snags.lock().expect("no job panics").push(said);
                    } else {
                        bad.push(format!("{}: nobody comes back from {what}", b.name));
                    }
                }
                false
            });
            for id in 0..doors as u16 {
                let door = shut.obstacles().door(id).expect("a door");
                if !inside(door.middle) {
                    continue;
                }
                for &p in &reach.at {
                    let off = (p.x - door.middle.x) * door.through.x
                        + (p.z - door.middle.z) * door.through.z;
                    let side = &worked[usize::from(id)][usize::from(off > 0.0)];
                    if off.abs() < BODY_RADIUS
                        || side.load(Ordering::Relaxed) > 0
                        || !within_reach(p, &door)
                    {
                        continue;
                    }
                    if shut
                        .obstacles()
                        .is_free_at(P2::of(p), BODY_RADIUS, Span::on_foot(p.y))
                        && can_touch(&shut, p, &door)
                    {
                        side.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        bad.extend(
            left.iter()
                .map(|(what, spot)| format!("{}: nobody comes to {what} at {spot:?}", b.name)),
        );
        bad
    });
    assert!(bad.is_empty(), "{} of {spots}: {bad:#?}", bad.len());
    // The shortest way in is now and then over a bench and a table, which is no
    // way out. A stair that is climbed and stops the same body coming down it
    // (a head under the turn above) shows here as a building's worth of them.
    let snags = snags.into_inner().expect("no job panics");
    println!("{} spots left by another way: {snags:#?}", snags.len());
    assert!(
        snags.len() * 50 <= spots,
        "too many places are not left the way they are come to: {snags:#?}"
    );
    let stuck: Vec<String> = worked
        .iter()
        .enumerate()
        .flat_map(|(id, sides)| {
            sides
                .iter()
                .enumerate()
                .filter(|(_, n)| n.load(Ordering::Relaxed) == 0)
                .map(move |(side, _)| (id, side))
        })
        .map(|(id, side)| {
            let door = shut.obstacles().door(id as u16).expect("a door");
            format!("door {id} at {:?} from side {side}", door.middle)
        })
        .collect();
    assert!(
        stuck.is_empty(),
        "{} of {doors} doors a body cannot work from both sides: {stuck:#?}",
        stuck.len()
    );
}

/// The walk along the town's walls is one way from the harbour round to the
/// harbour, through every tower and over every gate: from each piece of the
/// wall to the next and back without once standing on the ground.
#[test]
fn the_walk_along_coldruns_walls_is_one_way_from_harbour_to_harbour() {
    let t = town();
    let all = buildings();
    let piece = |name: &str| {
        all.iter()
            .find(|b| b.name == name)
            .unwrap_or_else(|| panic!("no {name} in the list"))
    };
    let bad = over_cores(WALL.len() - 1, |n| {
        let (a, b) = (piece(WALL[n]), piece(WALL[n + 1]));
        let inside = |p: Vec3f| {
            p.x >= a.lo.x.min(b.lo.x) - 1.0
                && p.x <= a.hi.x.max(b.hi.x) + 1.0
                && p.z >= a.lo.z.min(b.lo.z) - 1.0
                && p.z <= a.hi.z.max(b.hi.z) + 1.0
                && t.deck_at(p.x, p.z, p.y).is_some()
        };
        let top = |b: &Building| b.spots.last().expect("a spot at its top").clone();
        let (_, from) = top(a);
        let (what, to) = top(b);
        let mut w = Walker::new(&t);
        for (_, apart, ways) in &SEARCHES[..3] {
            let there = Reach::from(&mut w, &[from], inside, *apart, *ways);
            let Some(i) = there.nearest(to) else {
                continue;
            };
            let here = there.at[i];
            if w.along(here, there.back_from(i)).is_ok()
                || Reach::from(&mut w, &[here], inside, *apart, *ways)
                    .nearest(from)
                    .is_some()
            {
                return Vec::new();
            }
        }
        vec![format!(
            "no way from {} to {what} of {} and back",
            a.name, b.name
        )]
    });
    assert!(bad.is_empty(), "{bad:#?}");
}

/// How far outside its building's box a body has left it, metres.
const LEFT_IT: f32 = 0.6;
/// The harbour light's cone is drawn and is no solid, so its stair is under the
/// open sky as the solids have it: a body has left it only outside its walls.
const NO_ROOF: &str = "light_tower";
/// The most a tick carries a body: a push off what its rim is over (a run's step
/// is 0.25 m).
const CARRIED: f32 = BODY_RADIUS + 0.01;
/// The furthest one who left the world in a room is put back from where it stood,
/// over the ground, and no further down than it could jump: thirty places in the
/// town are on a handrail or under the rafters, and one is put on the floor beside.
const PUT_BACK: f32 = 0.6;

/// Whether nothing is over a body's head at `p`, a roof's ridge or the top of
/// a wall included.
fn under_the_sky(o: &Obstacles, p: Vec3f) -> bool {
    let up = |y: f32| Vec3f { x: p.x, y, z: p.z };
    o.ceiling(P2::of(p), 0.0, p.y + 1.0).is_none()
        && !o.sight_blocked(up(p.y + 1.5), up(p.y + 60.0))
}

/// Where a body stands free at `spot` or a third of a metre about it.
fn standing_at(t: &Terrain, spot: Vec3f) -> Option<Vec3f> {
    let from = Vec3f {
        y: spot.y + 0.02,
        ..spot
    };
    (0..=7)
        .flat_map(|r| (0..8).map(move |way| (0.05 * r as f32, eighth(way))))
        .map(|(r, d)| {
            let at = Vec3f {
                x: spot.x + r * d.x,
                y: 0.0,
                z: spot.z + r * d.z,
            };
            t.footing(from, at)
        })
        .find(|&p| {
            (p.y - spot.y).abs() < AT_UP
                && t.obstacles()
                    .is_free_at(P2::of(p), BODY_RADIUS, Span::on_foot(p.y))
        })
}

/// One of the eight ways round the compass.
fn eighth(way: usize) -> P2 {
    let a = std::f32::consts::FRAC_PI_4 * way as f32;
    P2::new(a.cos(), a.sin())
}

/// Windows are not doors, nor is a wall, a roof or a floor (the design's
/// exploit ledger, line 9): with every door in the town shut, a body that
/// starts in any room and walks and jumps wherever that takes it never comes
/// out of its building, nor on a tower's top (its stair ends at a door too).
/// No tick on the way carries it further than its own width, nowhere is it so
/// wedged that it cannot move, and one who leaves the world anywhere it came to
/// comes back there (half way up a stair it was taken for shut in, and put down
/// in the next room or the street).
#[test]
fn with_the_doors_shut_nobody_leaves_a_room_by_walking_and_jumping() {
    let t = town_shut();
    let o = t.obstacles();
    let all = buildings();
    let out_of_doors: Vec<Vec3f> = streets(&t, &all).values().map(|&(p, _)| p).collect();
    let places = AtomicUsize::new(0);
    let bad = over_cores(all.len(), |n| {
        let b = &all[n];
        let left_it = |p: Vec3f| {
            p.x < b.lo.x - LEFT_IT
                || p.x > b.hi.x + LEFT_IT
                || p.z < b.lo.z - LEFT_IT
                || p.z > b.hi.z + LEFT_IT
                || (b.name != NO_ROOF && under_the_sky(o, p))
        };
        let mut w = Walker::new(&t);
        let mut bad = Vec::new();
        // The places it has come to, each with the one it came from.
        let mut at: Vec<(Vec3f, usize)> = Vec::new();
        let mut seen: HashSet<(i32, i32, i32)> = HashSet::new();
        let mut is_new = |p: Vec3f| {
            seen.insert((
                (p.x / 0.25).floor() as i32,
                (p.z / 0.25).floor() as i32,
                (p.y / APART_UP).round() as i32,
            ))
        };
        for (what, spot) in &b.spots {
            // Not from a top, nor from a hall that stands open to the street.
            let open = under_the_sky(o, *spot)
                || out_of_doors
                    .iter()
                    .any(|p| p.xz_distance_to(*spot) <= 0.5 && (p.y - spot.y).abs() <= AT_UP);
            if open {
                continue;
            }
            let Some(start) = standing_at(&t, *spot) else {
                bad.push(format!("{}: nowhere to stand at {what}", b.name));
                continue;
            };
            if !is_new(start) {
                continue;
            }
            let mut next = at.len();
            at.push((start, SEED));
            while next < at.len() && bad.len() < 4 {
                let from = at[next].0;
                let way_there = || {
                    let back = |&k: &usize| (at[k].1 != SEED).then_some(at[k].1);
                    std::iter::successors(Some(next), back)
                        .take(5)
                        .map(|k| format!("({:.2} {:.2} {:.2})", at[k].0.x, at[k].0.y, at[k].0.z))
                        .collect::<Vec<_>>()
                        .join(" from ")
                };
                let back = o.place_player(&t, from);
                let down = from.y - back.y;
                if back.xz_distance_to(from) > PUT_BACK
                    || !(-0.01..=fall::JUMP_LIFT).contains(&down)
                {
                    bad.push(format!(
                        "{}: put back at {back:?}, at {}",
                        b.name,
                        way_there()
                    ));
                }
                let mut level = [false; 8];
                let mut stuck = true;
                let mut come_to = Vec::new();
                for i in 0..16 {
                    // A jump off a floor that goes on level that way comes to
                    // nothing that one from further along it does not.
                    let (way, jump) = (i % 8, i >= 8);
                    if jump && level[way] {
                        continue;
                    }
                    let (mut out, mut last, mut far) = (None, from, 0.0f32);
                    let to = w.bound(from, eighth(way), jump, |p| {
                        far = far.max(last.xz_distance_to(p));
                        last = p;
                        if out.is_none() && left_it(p) {
                            out = Some(p);
                        }
                    });
                    stuck &= far < 0.01;
                    if far > CARRIED {
                        bad.push(format!(
                            "{}: carried {far:.2} m in a tick from {from:?}, way {way} jump {jump}, at {}",
                            b.name,
                            way_there()
                        ));
                    }
                    if let Some(p) = out {
                        bad.push(format!(
                            "{}: out from {what} at {p:?}, way {way} jump {jump}, at {}",
                            b.name,
                            way_there()
                        ));
                    } else if let Some(to) = to {
                        if !jump {
                            level[way] =
                                (to.y - from.y).abs() < 0.01 && to.xz_distance_to(from) > 0.249;
                        }
                        come_to.push(to);
                    }
                }
                if stuck {
                    bad.push(format!("{}: stuck at {}", b.name, way_there()));
                }
                at.extend(
                    come_to
                        .into_iter()
                        .filter(|&to| is_new(to))
                        .map(|to| (to, next)),
                );
                next += 1;
            }
        }
        places.fetch_add(at.len(), Ordering::Relaxed);
        bad
    });
    let places = places.into_inner();
    println!("{places} places in the rooms");
    assert!(bad.is_empty(), "{} {bad:#?}", bad.len());
    assert!(places > 100_000, "the search went nowhere");
}

/// A vehicle is no way into a house. Wherever in or about a building of
/// Coldrun the landing rule would set a body down (`vehicles::landing_spot`),
/// a foot walks to that ground with every door in the town shut: the real
/// step, from the streets about the building, comes to it. So nobody is set
/// down in a room: not through a crack of sky between the halves of its roof
/// (a point fits through one, a body does not, and the rule asks of a body's
/// whole width), nor through a hole in it.
#[test]
fn a_vehicle_sets_nobody_down_where_no_foot_comes_with_the_doors_shut() {
    use super::vehicles::landing_spot;
    /// How far round a building the streets are walked, m.
    const ABOUT: f32 = 4.0;
    /// How near a landing spot a foot must have come, across and in height.
    const NEAR: f32 = 0.45;
    const NEAR_UP: f32 = 0.5;
    /// How finely each building and a pace round it are asked, m.
    const GRID: f32 = 0.2;
    let t = town_shut();
    let all = buildings();
    let out_of_doors: Vec<Vec3f> = streets(&t, &all).values().map(|&(p, _)| p).collect();
    let asked = AtomicUsize::new(0);
    let bad = over_cores(all.len(), |n| {
        let b = &all[n];
        let within = |p: Vec3f, by: f32| {
            p.x >= b.lo.x - by && p.x <= b.hi.x + by && p.z >= b.lo.z - by && p.z <= b.hi.z + by
        };
        let seeds: Vec<Vec3f> = out_of_doors
            .iter()
            .copied()
            .filter(|p| within(*p, ABOUT))
            .collect();
        let mut w = Walker::new(&t);
        let walked = Reach::from(&mut w, &seeds, |p| within(p, ABOUT), 0.25, 8);
        let mut by_cell: HashMap<(i32, i32), Vec<Vec3f>> = HashMap::new();
        for p in &walked.at {
            by_cell
                .entry((p.x.floor() as i32, p.z.floor() as i32))
                .or_default()
                .push(*p);
        }
        let came_to = |s: Vec3f| {
            let (cx, cz) = (s.x.floor() as i32, s.z.floor() as i32);
            (-1..=1).any(|dx| {
                (-1..=1).any(|dz| {
                    by_cell.get(&(cx + dx, cz + dz)).is_some_and(|ps| {
                        ps.iter()
                            .any(|p| p.xz_distance_to(s) <= NEAR && (p.y - s.y).abs() <= NEAR_UP)
                    })
                })
            })
        };
        let mut bad = Vec::new();
        if seeds.is_empty() {
            bad.push(format!("{}: no street about it", b.name));
        }
        let mut x = b.lo.x - 1.0;
        while x <= b.hi.x + 1.0 {
            let mut z = b.lo.z - 1.0;
            while z <= b.hi.z + 1.0 {
                if let Some(spot) = landing_spot(&t, x, z) {
                    asked.fetch_add(1, Ordering::Relaxed);
                    if !came_to(spot) {
                        bad.push(format!(
                            "{}: set down at ({:.1}, {:.2}, {:.1})",
                            b.name, spot.x, spot.y, spot.z
                        ));
                    }
                }
                z += GRID;
            }
            x += GRID;
        }
        bad
    });
    println!(
        "{} landing spots in and about {} buildings, {} of them no foot comes to",
        asked.load(Ordering::Relaxed),
        all.len(),
        bad.len()
    );
    assert!(
        bad.is_empty(),
        "a vehicle would set a body down where no foot walks with the doors shut: {:#?}",
        &bad[..bad.len().min(60)]
    );
}
