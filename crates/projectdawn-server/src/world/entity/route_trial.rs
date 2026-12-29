//! The route-map trial (2026-12-28): measurements for
//! `docs/design/mob_navigation.md` in the client repo, not game code.
//!
//! Two ways to make a map of where a creature can walk are tried on Coldrun:
//! a flood of the town by the creature's own step (`Feet::step_to`, the very
//! code its feet take), and Recast's voxel mesh (the Rust port `rerecast`)
//! fed the same ground and solids. Each is asked the same things: how much of
//! the town it reaches (the 619 named spots of `town_rooms.txt`, every one of
//! which a player's body walks to), what it costs to make, how big it is, and
//! what a search over it costs.
//!
//! Every test here is `#[ignore]`: run one by name, in release, with
//! `--nocapture`.

use crate::world::connection::Vec3f;
use crate::world::obstacles::{compiled_doors_open, P2};
use crate::world::terrain::{self, Terrain};
use crate::world::STARTER_SPAWN;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::time::Instant;

const ROOMS: &str = include_str!("../../../data/town_rooms.txt");
/// How far round the town's buildings the trial looks, metres.
const ROUND: f32 = 40.0;
/// Two floors nearer than this in height at one spot are one floor.
const FLOOR_APART: f32 = 0.25;
/// How near a named spot a place of the map must be (the room proofs' own).
const AT: f32 = 0.35;
const AT_UP: f32 = 0.3;

/// The eight ways of a step on the lattice.
const WAYS: [(i32, i32); 8] = [
    (1, 0),
    (-1, 0),
    (0, 1),
    (0, -1),
    (1, 1),
    (1, -1),
    (-1, 1),
    (-1, -1),
];

/// The town as the proofs read it: every door open.
fn town() -> Terrain {
    terrain::compiled()
        .clone()
        .with_obstacles(compiled_doors_open())
}

/// The named spots of the town, and the box round its buildings.
struct Spots {
    all: Vec<(String, String, Vec3f)>,
    lo: P2,
    hi: P2,
}

fn spots() -> Spots {
    let mut all = Vec::new();
    let (mut lo, mut hi) = (P2::of(STARTER_SPAWN), P2::of(STARTER_SPAWN));
    let mut building = String::new();
    for line in ROOMS.lines().filter(|l| !l.starts_with('#')) {
        let (kind, rest) = line.split_once(' ').expect("a kind and the rest");
        let numbers = |s: &str, n: usize| -> Vec<f32> {
            s.split(' ')
                .take(n)
                .map(|v| v.parse().expect("a number"))
                .collect()
        };
        match kind {
            "building" => {
                let (name, r) = rest.split_once(' ').expect("a name and a box");
                let r = numbers(r, 4);
                building = name.into();
                lo = P2::new(lo.x.min(r[0]), lo.z.min(r[1]));
                hi = P2::new(hi.x.max(r[2]), hi.z.max(r[3]));
            }
            "spot" => {
                let p = numbers(rest, 3);
                let what = rest.splitn(4, ' ').nth(3).expect("what it is");
                all.push((
                    building.clone(),
                    what.to_string(),
                    Vec3f {
                        x: p[0],
                        y: p[1],
                        z: p[2],
                    },
                ));
            }
            _ => {}
        }
    }
    // `PD_TRIAL_BOX=x0,z0,x1,z1` looks at one part of the town only.
    if let Some(b) = std::env::var("PD_TRIAL_BOX").ok().map(|v| {
        v.split(',')
            .filter_map(|c| c.trim().parse::<f32>().ok())
            .collect::<Vec<_>>()
    }) {
        assert_eq!(b.len(), 4, "PD_TRIAL_BOX=x0,z0,x1,z1");
        let (lo, hi) = (P2::new(b[0], b[1]), P2::new(b[2], b[3]));
        all.retain(|(_, _, at)| at.x >= lo.x && at.x <= hi.x && at.z >= lo.z && at.z <= hi.z);
        return Spots { all, lo, hi };
    }
    Spots {
        all,
        lo: P2::new(lo.x - ROUND, lo.z - ROUND),
        hi: P2::new(hi.x + ROUND, hi.z + ROUND),
    }
}

/// A place of the flooded map: where a creature stands, and which of the
/// eight ways it steps on from there (a bit a way; the place it comes to is
/// in `Flood::to`).
struct Place {
    at: Vec3f,
    ways: u8,
}

/// The town flooded by a creature's own step from the arrival point, on a
/// lattice of `cell` metres, floors apart in height kept apart.
struct Flood {
    cell: f32,
    /// Where the lattice's lines lie, off the round numbers the town's
    /// walls are built on (`PD_TRIAL_PHASE=x,z`, default none).
    phase: (f32, f32),
    places: Vec<Place>,
    /// For each place, the place each of its eight ways leads to.
    to: Vec<[u32; 8]>,
    by_key: HashMap<(i32, i32, i32), u32>,
    steps_asked: u64,
}

const NONE: u32 = u32::MAX;

impl Flood {
    fn key(&self, p: Vec3f) -> (i32, i32, i32) {
        let (ix, iz) = self.on(p.x, p.z);
        (ix, iz, (p.y / FLOOR_APART).round() as i32)
    }

    /// The lattice point nearest `(x, z)`.
    fn on(&self, x: f32, z: f32) -> (i32, i32) {
        (
            ((x - self.phase.0) / self.cell).round() as i32,
            ((z - self.phase.1) / self.cell).round() as i32,
        )
    }

    /// Where the lattice point `(ix, iz)` is.
    fn point(&self, ix: i32, iz: i32) -> (f32, f32) {
        (
            ix as f32 * self.cell + self.phase.0,
            iz as f32 * self.cell + self.phase.1,
        )
    }

    /// One step of a creature's own feet from `from` to the lattice point
    /// `(ix, iz)`: where it stands, when the step is taken clean (nothing
    /// turned it, no door asked for) and ends on that point.
    fn step(&self, t: &Terrain, from: Vec3f, ix: i32, iz: i32) -> Option<Vec3f> {
        let (x, z) = self.point(ix, iz);
        super::feet_step(t, from, Vec3f { x, y: from.y, z })
    }

    fn of(t: &Terrain, start: Vec3f, lo: P2, hi: P2, cell: f32) -> Flood {
        let phase = std::env::var("PD_TRIAL_PHASE")
            .ok()
            .map(|v| {
                v.split(',')
                    .filter_map(|c| c.trim().parse::<f32>().ok())
                    .collect::<Vec<_>>()
            })
            .map_or((0.0, 0.0), |p| (p[0], p[1]));
        let mut flood = Flood {
            cell,
            phase,
            places: Vec::new(),
            to: Vec::new(),
            by_key: HashMap::new(),
            steps_asked: 0,
        };
        // Onto the lattice from where a body arrives.
        let first = t.footing(start, start);
        let (ix, iz) = flood.on(first.x, first.z);
        let (x, z) = flood.point(ix, iz);
        let first = flood
            .step(t, first, ix, iz)
            .unwrap_or(Vec3f { x, y: first.y, z });
        flood.by_key.insert(flood.key(first), 0);
        flood.places.push(Place { at: first, ways: 0 });
        flood.to.push([NONE; 8]);
        let mut queue = VecDeque::from([0u32]);
        while let Some(i) = queue.pop_front() {
            let here = flood.places[i as usize].at;
            let (ix, iz) = flood.on(here.x, here.z);
            for (w, (dx, dz)) in WAYS.iter().enumerate() {
                let (nx, nz) = (ix + dx, iz + dz);
                let (x, z) = flood.point(nx, nz);
                if x < lo.x || x > hi.x || z < lo.z || z > hi.z {
                    continue;
                }
                flood.steps_asked += 1;
                let Some(there) = flood.step(t, here, nx, nz) else {
                    continue;
                };
                let key = flood.key(there);
                let j = match flood.by_key.get(&key) {
                    Some(&j) => j,
                    None => {
                        let j = flood.places.len() as u32;
                        flood.by_key.insert(key, j);
                        flood.places.push(Place { at: there, ways: 0 });
                        flood.to.push([NONE; 8]);
                        queue.push_back(j);
                        j
                    }
                };
                flood.places[i as usize].ways |= 1 << w;
                flood.to[i as usize][w] = j;
            }
        }
        flood
    }

    /// The place nearest `spot`, if one is at it.
    fn nearest(&self, spot: Vec3f) -> Option<u32> {
        let (cx, cz) = self.on(spot.x, spot.z);
        let reach = (AT / self.cell).ceil() as i32 + 1;
        let mut best: Option<(f32, u32)> = None;
        for ix in cx - reach..=cx + reach {
            for iz in cz - reach..=cz + reach {
                for dy in -2..=2 {
                    let ky = (spot.y / FLOOR_APART).round() as i32 + dy;
                    let Some(&j) = self.by_key.get(&(ix, iz, ky)) else {
                        continue;
                    };
                    let at = self.places[j as usize].at;
                    let d = at.xz_distance_to(spot);
                    if d <= AT && (at.y - spot.y).abs() <= AT_UP && best.is_none_or(|b| d < b.0) {
                        best = Some((d, j));
                    }
                }
            }
        }
        best.map(|b| b.1)
    }

    fn links(&self) -> usize {
        self.places
            .iter()
            .map(|p| p.ways.count_ones() as usize)
            .sum()
    }

    /// The links that go one way only (a step down that is not stepped up).
    fn one_way(&self) -> usize {
        let mut n = 0;
        for (i, to) in self.to.iter().enumerate() {
            for (w, &j) in to.iter().enumerate() {
                if j == NONE {
                    continue;
                }
                // The way back is the same pair of ways, swapped.
                let back = BACK[w];
                if self.to[j as usize][back] != i as u32 {
                    n += 1;
                }
            }
        }
        n
    }

    /// The shortest way over the lattice from `from` to `to`: its length in
    /// metres and how many places the search took off its heap. `None` when
    /// there is none.
    fn way(&self, from: u32, to: u32) -> (Option<f32>, usize) {
        #[derive(PartialEq)]
        struct At(f32, u32);
        impl Eq for At {}
        impl PartialOrd for At {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for At {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                other.0.total_cmp(&self.0)
            }
        }
        let goal = self.places[to as usize].at;
        let mut best: HashMap<u32, f32> = HashMap::from([(from, 0.0)]);
        let mut heap =
            BinaryHeap::from([At(self.places[from as usize].at.distance_to(goal), from)]);
        let mut taken = 0;
        while let Some(At(_, i)) = heap.pop() {
            taken += 1;
            if i == to {
                return (Some(best[&i]), taken);
            }
            let so_far = best[&i];
            let here = self.places[i as usize].at;
            for &j in &self.to[i as usize] {
                if j == NONE {
                    continue;
                }
                let there = self.places[j as usize].at;
                let d = so_far + here.distance_to(there);
                if best.get(&j).is_none_or(|&b| d < b - 1e-4) {
                    best.insert(j, d);
                    heap.push(At(d + there.distance_to(goal), j));
                }
            }
        }
        (None, taken)
    }
}

/// The flood cut into blocks: axis-aligned rectangles of places, each fully
/// linked inside (every place steps both ways to its four neighbours in the
/// block). Every solid's outline grown by a body's radius is wider than a
/// cell of the lattice, so none stands inside a cell whose four sides are
/// all walked both ways: a straight walk inside a block meets nothing.
struct Blocks {
    /// For each place, its block.
    of: Vec<u32>,
    /// How many blocks there are.
    count: usize,
}

fn blocks(flood: &Flood) -> Blocks {
    let mut left: HashMap<(i32, i32, i32), u32> = flood.by_key.clone();
    let both = |a: u32, w: usize| -> Option<u32> {
        let j = flood.to[a as usize][w];
        let back = BACK[w];
        (j != NONE && flood.to[j as usize][back] == a).then_some(j)
    };
    let mut keys: Vec<(i32, i32, i32)> = left.keys().copied().collect();
    keys.sort_unstable();
    let mut of = vec![NONE; flood.places.len()];
    let mut count = 0u32;
    for k in keys {
        let Some(&first) = left.get(&k) else {
            continue;
        };
        // Grow along +x, then rows along +z while the whole row is free and
        // linked to the row before it.
        let mut row = vec![first];
        while let Some(next) = both(*row.last().expect("a place"), 0) {
            let key = flood.key(flood.places[next as usize].at);
            if left.get(&key) != Some(&next) {
                break;
            }
            row.push(next);
        }
        let mut rows = vec![row];
        loop {
            let last = rows.last().expect("a row");
            let mut next_row = Vec::with_capacity(last.len());
            for (c, &p) in last.iter().enumerate() {
                let Some(below) = both(p, 2) else {
                    break;
                };
                let key = flood.key(flood.places[below as usize].at);
                if left.get(&key) != Some(&below) {
                    break;
                }
                if c > 0 && both(*next_row.last().expect("a place"), 0) != Some(below) {
                    break;
                }
                next_row.push(below);
            }
            if next_row.len() != last.len() {
                break;
            }
            rows.push(next_row);
        }
        for row in &rows {
            for &p in row {
                left.remove(&flood.key(flood.places[p as usize].at));
                of[p as usize] = count;
            }
        }
        count += 1;
    }
    Blocks {
        of,
        count: count as usize,
    }
}

/// The way back of each of the eight ways.
const BACK: [usize; 8] = [1, 0, 3, 2, 7, 6, 5, 4];

/// A way out of one block into another: a run of steps side by side from
/// places of the one to places of the other, along the stretch of border the
/// two share (`links[first..first + len]`, in order along it); or one step
/// from corner to corner, between two blocks that share no border.
#[derive(Clone, Copy)]
struct Door {
    from: u32,
    to: u32,
    first: u32,
    len: u32,
}

/// The blocks as a map to search: the ways out of each.
struct Routes {
    doors: Vec<Door>,
    /// The steps of every door: the place stepped from, the place stepped to.
    links: Vec<(u32, u32)>,
    /// For each block, the doors out of it (a slice of `doors`).
    out: Vec<(u32, u32)>,
}

fn routes(flood: &Flood, blocks: &Blocks) -> Routes {
    // Every straight step from one block into another, by (from, to, way),
    // in order along the border; and the corner steps apart.
    let mut crossings: Vec<(u32, u32, u8, i32, u32, u32)> = Vec::new();
    let mut corners: Vec<(u32, u32, u32, u32)> = Vec::new();
    for (i, to) in flood.to.iter().enumerate() {
        let here = flood.places[i].at;
        for (w, &j) in to.iter().enumerate() {
            if j == NONE || blocks.of[i] == blocks.of[j as usize] {
                continue;
            }
            let (from, into) = (blocks.of[i], blocks.of[j as usize]);
            match w {
                // Along the border: z for a step along x, x for one along z.
                0 | 1 => {
                    let along = (here.z / flood.cell).round() as i32;
                    crossings.push((from, into, w as u8, along, i as u32, j));
                }
                2 | 3 => {
                    let along = (here.x / flood.cell).round() as i32;
                    crossings.push((from, into, w as u8, along, i as u32, j));
                }
                _ => corners.push((from, into, i as u32, j)),
            }
        }
    }
    crossings.sort_unstable();
    let mut doors: Vec<Door> = Vec::new();
    let mut links: Vec<(u32, u32)> = Vec::with_capacity(crossings.len());
    let mut joined: std::collections::HashSet<(u32, u32)> = Default::default();
    let mut k = 0;
    while k < crossings.len() {
        let (from, to, w, mut along, ..) = crossings[k];
        let mut end = k + 1;
        while end < crossings.len()
            && (crossings[end].0, crossings[end].1, crossings[end].2) == (from, to, w)
            && crossings[end].3 == along + 1
        {
            along += 1;
            end += 1;
        }
        doors.push(Door {
            from,
            to,
            first: links.len() as u32,
            len: (end - k) as u32,
        });
        links.extend(crossings[k..end].iter().map(|c| (c.4, c.5)));
        joined.insert((from, to));
        k = end;
    }
    // A step from corner to corner is a way of its own only between two
    // blocks that share no stretch of border.
    corners.sort_unstable();
    for (from, to, i, j) in corners {
        if joined.insert((from, to)) {
            doors.push(Door {
                from,
                to,
                first: links.len() as u32,
                len: 1,
            });
            links.push((i, j));
        }
    }
    doors.sort_unstable_by_key(|d| d.from);
    let mut out = vec![(0u32, 0u32); blocks.count];
    let mut k = 0;
    while k < doors.len() {
        let from = doors[k].from;
        let mut end = k;
        while end < doors.len() && doors[end].from == from {
            end += 1;
        }
        out[from as usize] = (k as u32, end as u32);
        k = end;
    }
    Routes { doors, links, out }
}

impl Routes {
    /// The step of the door `d` to go through on the way from `from` to
    /// `goal`: the one nearest where the straight line between them crosses
    /// the door's stretch of border, or its nearer end.
    fn through(&self, flood: &Flood, d: &Door, from: Vec3f, goal: Vec3f) -> u32 {
        if d.len == 1 {
            return d.first;
        }
        let at = |p: u32| flood.places[p as usize].at;
        let (a, b) = (
            at(self.links[d.first as usize].0),
            at(self.links[(d.first + d.len - 1) as usize].0),
        );
        // Where from->goal crosses the line a->b, as a share of a->b.
        let (rx, rz) = (goal.x - from.x, goal.z - from.z);
        let (sx, sz) = (b.x - a.x, b.z - a.z);
        let cross = rx * sz - rz * sx;
        let share = if cross.abs() > 1e-6 {
            ((a.x - from.x) * rz - (a.z - from.z) * rx) / cross
        } else if a.distance_to(goal) <= b.distance_to(goal) {
            // Alongside the border: the end nearer the goal.
            0.0
        } else {
            1.0
        };
        let k = (share.clamp(0.0, 1.0) * (d.len - 1) as f32).round() as u32;
        d.first + k.min(d.len - 1)
    }

    /// The shortest way found from the place `from` to the place `to` by the
    /// doors between blocks: the points to walk through, its length, and how
    /// many doors the search took off its heap. `None` when there is none.
    fn way(
        &self,
        flood: &Flood,
        blocks: &Blocks,
        from: u32,
        to: u32,
    ) -> (Option<(Vec<Vec3f>, f32)>, usize) {
        #[derive(PartialEq)]
        struct At(f32, u32);
        impl Eq for At {}
        impl PartialOrd for At {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for At {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                other.0.total_cmp(&self.0)
            }
        }
        const GOAL: u32 = u32::MAX;
        let at = |p: u32| flood.places[p as usize].at;
        let (start, goal) = (at(from), at(to));
        let (first, last) = (blocks.of[from as usize], blocks.of[to as usize]);
        if first == last {
            return (Some((vec![start, goal], start.distance_to(goal))), 0);
        }
        // For each door reached: the way so far, the door before it, and the
        // step of it gone through.
        let mut best: HashMap<u32, (f32, u32, u32)> = HashMap::new();
        let mut heap = BinaryHeap::new();
        let reach = |best: &mut HashMap<u32, (f32, u32, u32)>,
                     heap: &mut BinaryHeap<At>,
                     k: u32,
                     from_at: Vec3f,
                     so_far: f32,
                     before: u32| {
            let d = &self.doors[k as usize];
            let step = self.through(flood, d, from_at, goal);
            let (i, j) = self.links[step as usize];
            let g = so_far + from_at.distance_to(at(i)) + at(i).distance_to(at(j));
            if best.get(&k).is_none_or(|&(b, _, _)| g < b - 1e-4) {
                best.insert(k, (g, before, step));
                heap.push(At(g + at(j).distance_to(goal), k));
            }
        };
        let (lo, hi) = self.out[first as usize];
        for k in lo..hi {
            reach(&mut best, &mut heap, k, start, 0.0, GOAL);
        }
        let mut taken = 0;
        let mut end: Option<(f32, u32)> = None;
        while let Some(At(f, k)) = heap.pop() {
            taken += 1;
            if k == GOAL {
                break;
            }
            let (g, _, step) = best[&k];
            let stood = at(self.links[step as usize].1);
            if f > g + stood.distance_to(goal) + 1e-3 {
                // An older, longer way to this door.
                continue;
            }
            let d = self.doors[k as usize];
            if d.to == last {
                let total = g + stood.distance_to(goal);
                if end.is_none_or(|(b, _)| total < b) {
                    end = Some((total, k));
                    heap.push(At(total, GOAL));
                }
                continue;
            }
            let (lo, hi) = self.out[d.to as usize];
            for n in lo..hi {
                reach(&mut best, &mut heap, n, stood, g, k);
            }
        }
        let Some((len, mut k)) = end else {
            return (None, taken);
        };
        let mut points = vec![goal];
        while k != GOAL {
            let (_, before, step) = best[&k];
            let (i, j) = self.links[step as usize];
            points.push(at(j));
            points.push(at(i));
            k = before;
        }
        points.push(start);
        points.reverse();
        (Some((points, len)), taken)
    }
}

/// Whether a creature's own feet walk straight from `from` to `to`, clean, in
/// steps of `step`, and come to stand on `to`'s floor (not the storey under
/// it, or over it): where they stand at the end, and the steps asked.
fn walks(t: &Terrain, from: Vec3f, to: Vec3f, step: f32, asked: &mut usize) -> Option<Vec3f> {
    let mut at = from;
    while at.xz_distance_to(to) > 1e-3 {
        *asked += 1;
        at = super::feet_step(t, at, at.step_toward(to, step))?;
    }
    ((at.y - to.y).abs() <= AT_UP).then_some(at)
}

/// A route walked by a creature's own feet, point to point: how far along it
/// they got (the points passed), of how many.
fn walk_route(t: &Terrain, points: &[Vec3f], step: f32, asked: &mut usize) -> usize {
    let mut at = points[0];
    for (k, to) in points.iter().enumerate().skip(1) {
        match walks(t, at, *to, step, asked) {
            Some(stood) => at = stood,
            None => return k - 1,
        }
    }
    points.len() - 1
}

/// How near a point of its route a walking creature turns to the next.
const TURNS_AT: f32 = 0.05;

/// The same walk as a chase takes it (`Feet::step_to`): a slide along a wall
/// is a step, and only a step that is held ends it. Where the feet stand
/// within `TURNS_AT` of `to` and on its floor, or `None`.
fn goes(t: &Terrain, from: Vec3f, to: Vec3f, step: f32, asked: &mut usize) -> Option<Vec3f> {
    let mut feet = super::Feet {
        at: from,
        detour: None,
        swims: false,
        doors: super::Doors::Wall,
        through: None,
    };
    let most = (from.xz_distance_to(to) / step).ceil() as usize * 2 + 8;
    for _ in 0..most {
        let left = feet.at.xz_distance_to(to);
        if left <= TURNS_AT {
            return ((feet.at.y - to.y).abs() <= AT_UP).then_some(feet.at);
        }
        *asked += 1;
        if feet.step_to(t, to, step.min(left)).stride == super::Stride::Held {
            return None;
        }
    }
    None
}

/// A route walked as a chase would walk it (`goes`): how far along it.
fn go_route(t: &Terrain, points: &[Vec3f], step: f32, asked: &mut usize) -> usize {
    let mut at = points[0];
    for (k, to) in points.iter().enumerate().skip(1) {
        match goes(t, at, *to, step, asked) {
            Some(stood) => at = stood,
            None => return k - 1,
        }
    }
    points.len() - 1
}

/// The route with the points it does not need left out: from each point kept,
/// the furthest of the next `AHEAD` that the feet walk straight to.
fn straightened(t: &Terrain, points: &[Vec3f], step: f32, asked: &mut usize) -> Vec<Vec3f> {
    const AHEAD: usize = 12;
    let mut kept = vec![points[0]];
    let mut at = points[0];
    let mut k = 0;
    while k + 1 < points.len() {
        let mut next = k + 1;
        let mut stood = None;
        for far in (k + 2..=(k + AHEAD).min(points.len() - 1)).rev() {
            if let Some(s) = walks(t, at, points[far], step, asked) {
                next = far;
                stood = Some(s);
                break;
            }
        }
        at = stood.unwrap_or(points[next]);
        kept.push(points[next]);
        k = next;
    }
    kept
}

fn length(points: &[Vec3f]) -> f32 {
    points.windows(2).map(|w| w[0].distance_to(w[1])).sum()
}

fn report_reach(name: &str, s: &Spots, reached: impl Fn(Vec3f) -> bool) -> usize {
    let mut missed: HashMap<String, usize> = HashMap::new();
    let mut n = 0;
    for (building, what, at) in &s.all {
        if reached(*at) {
            n += 1;
        } else {
            *missed
                .entry(format!(
                    "{} ({})",
                    building,
                    what.split(' ').next().unwrap_or("")
                ))
                .or_default() += 1;
        }
    }
    println!("{name}: {n} of {} named spots reached", s.all.len());
    // By storey: how far each spot is over the lowest spot of its building.
    let mut lowest: HashMap<&str, f32> = HashMap::new();
    for (building, _, at) in &s.all {
        let low = lowest.entry(building.as_str()).or_insert(f32::INFINITY);
        *low = low.min(at.y);
    }
    let mut storeys: std::collections::BTreeMap<i32, (usize, usize)> = Default::default();
    for (building, _, at) in &s.all {
        let storey = ((at.y - lowest[building.as_str()]) / 2.6).round() as i32;
        let e = storeys.entry(storey).or_default();
        e.1 += 1;
        if reached(*at) {
            e.0 += 1;
        }
    }
    for (storey, (got, of)) in &storeys {
        println!("    storey {storey}: {got} of {of}");
    }
    let mut missed: Vec<_> = missed.into_iter().collect();
    missed.sort();
    let show = if std::env::var("PD_TRIAL_MISSED").is_ok() {
        400
    } else {
        12
    };
    for (what, count) in missed.iter().take(show) {
        println!("    not reached: {what} x{count}");
    }
    if missed.len() > show {
        println!("    ... and {} more kinds", missed.len() - show);
    }
    n
}

/// The flood by a creature's own step, at three lattice sizes.
#[test]
#[ignore = "a measurement for the route-map design note, minutes long"]
fn the_town_flooded_by_a_creatures_own_step() {
    let t = town();
    let s = spots();
    println!(
        "window: x {:.0}..{:.0}, z {:.0}..{:.0} ({:.0} m by {:.0} m), {} named spots",
        s.lo.x,
        s.hi.x,
        s.lo.z,
        s.hi.z,
        s.hi.x - s.lo.x,
        s.hi.z - s.lo.z,
        s.all.len()
    );
    let cells: Vec<f32> = std::env::var("PD_TRIAL_CELLS")
        .ok()
        .map(|v| v.split(',').filter_map(|c| c.parse().ok()).collect())
        .unwrap_or_else(|| vec![0.25, 0.2]);
    for cell in cells {
        let began = Instant::now();
        // `PD_TRIAL_SEED=x,z` floods from there (a box out in the wild).
        let asked_seed = std::env::var("PD_TRIAL_SEED").ok().map(|v| {
            v.split(',')
                .filter_map(|c| c.trim().parse::<f32>().ok())
                .collect::<Vec<_>>()
        });
        let seed = if let Some(xz) = asked_seed {
            assert_eq!(xz.len(), 2, "PD_TRIAL_SEED=x,z");
            Vec3f {
                x: xz[0],
                y: t.ground(xz[0], xz[1]),
                z: xz[1],
            }
        } else if std::env::var("PD_TRIAL_BOX").is_ok() {
            s.all
                .iter()
                .filter(|(_, what, _)| what.starts_with("outside"))
                .map(|(_, _, at)| *at)
                .next()
                .unwrap_or(STARTER_SPAWN)
        } else {
            STARTER_SPAWN
        };
        let flood = Flood::of(&t, seed, s.lo, s.hi, cell);
        let took = began.elapsed().as_secs_f32();
        println!(
            "\ncell {cell} m: {} places, {} links ({} one way), {} steps asked, {:.1} s ({:.2} us a step)",
            flood.places.len(),
            flood.links(),
            flood.one_way(),
            flood.steps_asked,
            took,
            took * 1e6 / flood.steps_asked as f32
        );
        let floors: std::collections::HashSet<i32> = flood.by_key.keys().map(|k| k.2).collect();
        println!(
            "    heights from {:.1} to {:.1} m",
            floors.iter().min().map_or(0.0, |k| *k as f32 * FLOOR_APART),
            floors.iter().max().map_or(0.0, |k| *k as f32 * FLOOR_APART)
        );
        report_reach(&format!("cell {cell} m"), &s, |spot| {
            flood.nearest(spot).is_some()
        });
        let began = Instant::now();
        let blocks = blocks(&flood);
        println!(
            "    {} blocks ({:.1} places a block), {:.2} s to merge",
            blocks.count,
            flood.places.len() as f32 / blocks.count as f32,
            began.elapsed().as_secs_f32()
        );
        let began = Instant::now();
        let routes = routes(&flood, &blocks);
        println!(
            "    {} ways out of blocks ({:.1} a block), {:.2} s to find",
            routes.doors.len(),
            routes.doors.len() as f32 / blocks.count as f32,
            began.elapsed().as_secs_f32()
        );
        // The same searches over the blocks, and each route walked by a
        // creature's own feet (a step of 0.125 m: 2.5 m a second).
        let lattice_too = std::env::var("PD_TRIAL_NO_LATTICE").is_err();
        let began = Instant::now();
        let mut found: Vec<(Vec<Vec3f>, f32, u32)> = Vec::new();
        let (mut taken, mut most) = (0usize, 0usize);
        for (_, _, at) in &s.all {
            let Some(to) = flood.nearest(*at) else {
                continue;
            };
            let (way, n) = routes.way(&flood, &blocks, 0, to);
            taken += n;
            most = most.max(n);
            if let Some((points, len)) = way {
                found.push((points, len, to));
            }
        }
        let took = began.elapsed().as_secs_f32();
        println!(
            "    {} searches over the blocks: {:.3} ms each on average, {} ways out taken on average, {} at most",
            found.len(),
            took * 1e3 / found.len().max(1) as f32,
            taken / found.len().max(1),
            most
        );
        let (mut whole, mut asked, mut longer) = (0usize, 0usize, 0.0f64);
        let (mut points_all, mut kept_all, mut asked_straight, mut shorter) =
            (0usize, 0usize, 0usize, 0.0f64);
        let mut whole_straight = 0usize;
        let (mut gone, mut gone_straight) = ([0usize; 3], [0usize; 3]);
        let began = Instant::now();
        // Where a route was not walked: inside a block or across a border,
        // and with which other steps that leg is walked.
        let (mut inside, mut across) = (0usize, 0usize);
        let mut other_steps: std::collections::BTreeMap<String, usize> = Default::default();
        for (points, len, to) in &found {
            let got = walk_route(&t, points, 0.125, &mut asked);
            if got == points.len() - 1 {
                whole += 1;
            } else {
                // Legs go start -> out, out -> in (across a border), in -> out, ...
                let (a, b) = (points[got], points[got + 1]);
                if got % 2 == 1 {
                    across += 1;
                } else {
                    inside += 1;
                }
                let mut with = Vec::new();
                for step in [0.05f32, 0.09, 0.1, 0.2, 0.225, 0.3] {
                    if walks(&t, a, b, step, &mut 0).is_some() {
                        with.push(format!("{step}"));
                    }
                }
                *other_steps.entry(with.join(",")).or_default() += 1;
                if std::env::var("PD_TRIAL_MISSED").is_ok() {
                    println!(
                        "    not walked: leg {got} of {} ({}), {:.2} m, from {a:?} to {b:?}; walked in steps of [{}]",
                        points.len() - 1,
                        if got % 2 == 1 { "across a border" } else { "inside a block" },
                        a.xz_distance_to(b),
                        with.join(", ")
                    );
                }
            }
            let straight = straightened(&t, points, 0.125, &mut asked_straight);
            let mut again = 0;
            if walk_route(&t, &straight, 0.125, &mut again) == straight.len() - 1 {
                whole_straight += 1;
            }
            // And as a chase walks them, at three paces a creature has.
            for (k, step) in [0.09f32, 0.125, 0.225].into_iter().enumerate() {
                if go_route(&t, points, step, &mut 0) == points.len() - 1 {
                    gone[k] += 1;
                }
                if go_route(&t, &straight, step, &mut 0) == straight.len() - 1 {
                    gone_straight[k] += 1;
                }
            }
            points_all += points.len();
            kept_all += straight.len();
            if lattice_too {
                if let (Some(best), _) = flood.way(0, *to) {
                    longer += f64::from(*len / best.max(0.01));
                    shorter += f64::from(length(&straight) / best.max(0.01));
                }
            }
        }
        let n = found.len().max(1);
        println!(
            "    {} of {} routes walked to the end by a creature's own feet ({} steps asked, {:.1} s)",
            whole,
            found.len(),
            asked,
            began.elapsed().as_secs_f32()
        );
        println!(
            "    not walked: {inside} inside a block, {across} across a border; the leg walked in other steps: {other_steps:?}"
        );
        println!(
            "    straightened: {} of {} walked to the end; {:.1} points a route down to {:.1}; {} steps asked a route to straighten",
            whole_straight,
            found.len(),
            points_all as f32 / n as f32,
            kept_all as f32 / n as f32,
            asked_straight / n
        );
        println!(
            "    walked as a chase walks (a slide is a step), at 0.09, 0.125 and 0.225 m a step: {gone:?} of {} routes, {gone_straight:?} straightened",
            found.len()
        );
        if lattice_too {
            println!(
                "    against the shortest way over the lattice: {:.3} times as long by the blocks, {:.3} straightened",
                longer / n as f64,
                shorter / n as f64
            );
        }
        if !lattice_too {
            continue;
        }
        // Searches from the arrival point to every named spot reached.
        let began = Instant::now();
        let (mut ways, mut taken, mut longest, mut most) = (0usize, 0usize, 0.0f32, 0usize);
        for (_, _, at) in &s.all {
            let Some(to) = flood.nearest(*at) else {
                continue;
            };
            let (len, n) = flood.way(0, to);
            if let Some(len) = len {
                ways += 1;
                longest = longest.max(len);
            }
            taken += n;
            most = most.max(n);
        }
        let took = began.elapsed().as_secs_f32();
        println!(
            "    {} searches over the lattice: {:.2} ms each on average, {} places taken on average, {} at most, the longest way {:.0} m",
            ways,
            took * 1e3 / ways.max(1) as f32,
            taken / ways.max(1),
            most,
            longest
        );
    }
}
