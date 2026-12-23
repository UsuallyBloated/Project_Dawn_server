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
use super::obstacles::{compiled, compiled_doors_open, Span, BODY_RADIUS, P2};
use super::obstacles_content::{walk_tree, walks_home, WALK_CELL};
use super::terrain::{self, Terrain};
use super::tick::run_body_step;
use super::{RUN_SPEED, STARTER_SPAWN, TICK_DT};
use renet::RenetServer;
use std::collections::{HashSet, VecDeque};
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
/// find wrong.
fn over_cores(n: usize, job: impl Fn(usize) -> Vec<String> + Sync) -> Vec<String> {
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

/// Every room of every building, from the arrival point and back; and, on the
/// way, every door tried from both sides of it, shut, with everything else in
/// the town shut too.
#[test]
fn every_room_in_coldrun_is_walked_to_from_the_arrival_point_and_left_again() {
    let t = town();
    let shut = terrain::compiled()
        .clone()
        .with_obstacles(Arc::clone(compiled()));
    let all = buildings();
    let spots: usize = all.iter().map(|b| b.spots.len()).sum();
    assert!(
        all.len() >= 75 && spots >= 600,
        "the list is the whole town"
    );

    // The streets, once, from the arrival point: the cells a body walks to
    // out of doors.
    let (mut lo, mut hi) = (P2::of(STARTER_SPAWN), P2::of(STARTER_SPAWN));
    for b in &all {
        lo = P2::new(lo.x.min(b.lo.x), lo.z.min(b.lo.z));
        hi = P2::new(hi.x.max(b.hi.x), hi.z.max(b.hi.z));
    }
    let window = (
        lo.x - STREETS,
        lo.z - STREETS,
        hi.x + STREETS,
        hi.z + STREETS,
    );
    let streets = walk_tree(&t, STARTER_SPAWN, window, WALK_CELL);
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
