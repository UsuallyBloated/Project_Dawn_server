//! A route over the map (docs/design/mob_navigation.md, section 4): the
//! places a land creature turns at on its way from where it stands to within
//! its reach of whoever it is after, and the steps its feet take between
//! them.
//!
//! The search (`find`) goes from way out to way out: what it weighs is a way
//! out with the step of it that is taken, by the lattice's own lengths over
//! the ground plane. It looks no further from its target than the creature's
//! leash, through no doorway whose door is shut to it, and at no more ways
//! out than `WAYS_MOST`.
//!
//! The walk is the creature's own feet (`Route::step`, `take`), a whole
//! lattice step at a time from place to place: so every step it takes on a
//! route is a step the map was made from, at whatever pace it goes, and no
//! step ends between two places (where a step of another length is refused:
//! over a crack the lattice stepped across, at the edge of a tread). Inside
//! a block it keeps to the straight line between two corners; a corner step
//! its feet refuse there (a block holds the four straight ones only) it takes
//! as a straight one. Out of a block it takes the step of the way out.
//!
//! Nothing here says whether a creature may be hit, when it gives up or whom
//! it is after: that is its chase's (`entity.rs`, rule C5).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use super::{
    has_a_tile, lattice_of, point, tile_of, Block, Routes, Way, CELL, NO_DOOR, PHASE, TILE, WAYS,
};
use crate::world::connection::Vec3f;
use crate::world::entity::feet_step;
use crate::world::obstacles::STEP_UP;
use crate::world::terrain::Terrain;

/// What share of its reach of whoever it is after a route ends within: on a
/// place its swing is in reach from, with a little to spare.
pub const ENDS_WITHIN: f32 = 0.9;
/// What share of its leash of them a route keeps within, over the ground
/// plane: its chase drops whoever is further from it than its leash, and a
/// route along the very edge of that would be dropped at the first pace they
/// took (`entity/assist.rs` keeps the same share for the same reason).
pub const KEEPS_WITHIN: f32 = 0.9;
/// And in three dimensions, the heights counted.
const KEEPS_WITHIN_UP: f32 = 0.98;
/// What a shut door on the way costs one that opens doors, metres: it stands
/// at the leaf until the door is opened for it.
const SHUT_DOOR_M: f32 = 2.0;
/// The most ways out one search takes up. A search is held to its leash, so
/// it comes to this only where the map is at its thickest.
pub const WAYS_MOST: u32 = 4_000;
/// The most places it begins from.
const STARTS_MOST: usize = 16;
/// How near a place a body is that stands on it, metres over the ground and
/// up or down.
const ON_IT: (f32, f32) = (1e-3, 0.01);

/// A place of the map: its block, and its lattice point in the plate's own
/// numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Place {
    pub block: u32,
    pub ix: i32,
    pub iz: i32,
}

impl Place {
    fn at(self) -> (i32, i32) {
        (self.ix, self.iz)
    }
}

/// Who asks for a route, and to whom.
#[derive(Debug, Clone, Copy)]
pub struct Ask {
    /// Where the creature stands.
    pub from: Vec3f,
    /// Where whoever it is after stands.
    pub to: Vec3f,
    /// How far it strikes.
    pub reach: f32,
    /// How far from itself it keeps after anybody (`Entity::leash_range`).
    pub leash: f32,
    /// Whether a shut door is one it opens.
    pub opens_doors: bool,
}

/// A route: the places it turns at. The first is a place one step of its feet
/// from where the creature stood when it asked, the last a place within its
/// reach of whoever it was after; two that follow one another lie in one
/// block, or are the two ends of a step out of one block into the next.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub corners: Vec<Place>,
    /// From the first corner to the last as the lattice goes, metres over
    /// the ground plane.
    pub length: f32,
}

/// Why there is no route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRoute {
    /// The creature stands where the map has no place a step of its feet
    /// comes to.
    OffTheMap,
    /// No place of the map is within its reach of whoever it is after.
    NobodyNear,
    /// The map has no way from the one to the other within its leash and by
    /// the doors that are open to it.
    NoWay,
    /// The search took up `WAYS_MOST` ways out and had not come there.
    TooFar,
}

/// What a search looked at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spent {
    /// Ways out taken up.
    pub ways: u32,
    /// Blocks gone through for where it begins and where it ends.
    pub blocks: u32,
}

/// Where the place `place` is; `None` where the map has no such place.
pub fn pos_of(routes: &Routes, terrain: &Terrain, place: Place) -> Option<Vec3f> {
    let block = routes.block(place.block)?;
    if !has_a_tile(place.ix, place.iz) {
        return None;
    }
    let (tile, (lx, lz)) = tile_of(place.ix, place.iz);
    (tile == block.tile && block.holds(lx, lz)).then(|| routes.place_at(terrain, block, lx, lz))
}

/// The step from where a creature stands, `from`, to the place `to`, by its
/// own feet (`feet_step`: clean, a shut door wall to it): the place itself
/// when its feet take that step and it ends in `to`'s block, `None` when
/// they do not.
///
/// A step ends a hair off the lattice point it was sent to. The place is the
/// point itself, where the making stood a body and stepped on from, and so
/// that is where a creature that took the step stands: its next step is then
/// the very one the map was made from.
pub fn take(routes: &Routes, terrain: &Terrain, from: Vec3f, to: Place) -> Option<Vec3f> {
    let there = pos_of(routes, terrain, to)?;
    if on_it(from, there) {
        return Some(there);
    }
    let ended = feet_step(terrain, from, there)?;
    (routes.stepped_to(terrain, ended) == Some(to.block)).then_some(there)
}

fn on_it(body: Vec3f, place: Vec3f) -> bool {
    body.xz_distance_to(place) <= ON_IT.0 && (body.y - place.y).abs() <= ON_IT.1
}

/// Whether a door `b` names is shut as the doors stand: nobody stands in it
/// then.
fn shut_now(terrain: &Terrain, b: &Block) -> bool {
    b.doors
        .iter()
        .any(|&door| door != NO_DOOR && !terrain.obstacles().is_open(door))
}

/// The length of the lattice's shortest walk between two of its points with
/// nothing in the way, metres: corner steps while both numbers differ, then
/// straight ones.
fn octile(a: (i32, i32), b: (i32, i32)) -> f32 {
    let (dx, dz) = (a.0.abs_diff(b.0), a.1.abs_diff(b.1));
    CELL * (dx.max(dz) as f32 + (std::f32::consts::SQRT_2 - 1.0) * dx.min(dz) as f32)
}

/// How long one step by `way` is, metres over the ground plane.
fn step_len(way: u8) -> f32 {
    if way < 4 {
        CELL
    } else {
        CELL * std::f32::consts::SQRT_2
    }
}

/// How far the lattice point `p` is from `to` over the ground plane.
fn off(p: (i32, i32), to: Vec3f) -> f32 {
    let (x, z) = point(p.0, p.1);
    ((x - to.x).powi(2) + (z - to.z).powi(2)).sqrt()
}

/// The place the step of `way` out of `block` is taken from on a walk from
/// the lattice point `s` toward `t` (in lattice steps, not whole ones), so
/// that the way there and on is the shortest: where the straight line between
/// them crosses the stretch; with both on one side of it, where the line does
/// that is thrown back by it as light is by a mirror; and past an end of the
/// stretch, that end.
fn crossing(block: &Block, way: &Way, s: (i32, i32), t: (f32, f32)) -> (i32, i32) {
    let (fx, fz) = block.lattice(way.from.0, way.from.1);
    let s = (s.0 as f32, s.1 as f32);
    // Each of them across the stretch and along it.
    let (s, t, at) = if lies_along_x(way) {
        ((s.1, s.0), (t.1, t.0), fz as f32)
    } else {
        (s, t, fx as f32)
    };
    let (there, on) = ((at - s.0).abs(), (t.0 - at).abs());
    let share = if there + on > 0.0 {
        there / (there + on)
    } else {
        0.0
    };
    on_stretch(block, way, s.1 + share * (t.1 - s.1))
}

/// The place of `way`'s stretch nearest the lattice point `t`.
fn place_nearest(block: &Block, way: &Way, t: (f32, f32)) -> (i32, i32) {
    on_stretch(block, way, if lies_along_x(way) { t.0 } else { t.1 })
}

/// Whether the places `way`'s steps are taken from lie in a row along x (its
/// steps go along z), and not along z.
fn lies_along_x(way: &Way) -> bool {
    way.way >= 2
}

/// The place of `way`'s stretch out of `block` nearest `along`, a number of
/// the lattice on the stretch's own line.
fn on_stretch(block: &Block, way: &Way, along: f32) -> (i32, i32) {
    let (fx, fz) = block.lattice(way.from.0, way.from.1);
    let last = (i32::from(way.len) - 1).max(0);
    let first = if lies_along_x(way) { fx } else { fz };
    // (No number, or one past any stretch, ends at an end of it.)
    let k = ((along - first as f32).round() as i32).clamp(0, last);
    if lies_along_x(way) {
        (fx + k, fz)
    } else {
        (fx, fz + k)
    }
}

/// The places within `ENDS_WITHIN` of the creature's reach of whoever it is
/// after, in three dimensions, block by block: where a route may end. None in
/// a block that is `closed` to it.
fn ends(
    routes: &Routes,
    terrain: &Terrain,
    ask: &Ask,
    closed: &dyn Fn(&Block) -> bool,
    spent: &mut Spent,
) -> HashMap<u32, Vec<(i32, i32)>> {
    let mut found: HashMap<u32, Vec<(i32, i32)>> = HashMap::new();
    let Some((cx, cz)) = lattice_of(terrain, ask.to) else {
        return found;
    };
    let within = ask.reach * ENDS_WITHIN;
    let reach = (within / CELL).ceil() as i32 + 1;
    let (x0, x1, z0, z1) = (cx - reach, cx + reach, cz - reach, cz + reach);
    for tz in z0.div_euclid(TILE)..=z1.div_euclid(TILE) {
        for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
            let (Ok(tile_x), Ok(tile_z)) = (i16::try_from(tx), i16::try_from(tz)) else {
                continue;
            };
            let (first, blocks) = routes.tile_blocks((tile_x, tile_z));
            // The box in this tile's own numbers.
            let (ox, oz) = (tx * TILE, tz * TILE);
            for (k, b) in blocks.iter().enumerate() {
                spent.blocks += 1;
                let (lx0, lx1) = (i32::from(b.x0).max(x0 - ox), i32::from(b.x1).min(x1 - ox));
                let (lz0, lz1) = (i32::from(b.z0).max(z0 - oz), i32::from(b.z1).min(z1 - oz));
                if lx0 > lx1 || lz0 > lz1 || closed(b) {
                    continue;
                }
                for lz in lz0..=lz1 {
                    for lx in lx0..=lx1 {
                        let (ix, iz) = (ox + lx, oz + lz);
                        let (x, z) = point(ix, iz);
                        let flat = (x - ask.to.x).powi(2) + (z - ask.to.z).powi(2);
                        if !(flat <= within * within) {
                            continue;
                        }
                        let y = routes.height_at(terrain, b, lx as u16, lz as u16);
                        if flat + (y - ask.to.y).powi(2) <= within * within {
                            found.entry(first + k as u32).or_default().push((ix, iz));
                        }
                    }
                }
            }
        }
    }
    found
}

/// The places a route may begin on, each with how far off it is: those of
/// the lattice points round where the creature stands that one clean step of
/// its feet comes to (or that it stands on). A body against a wall stands a
/// hand off the lattice, and the point nearest it may be one where nobody
/// fits; the next one over is its place. (A doorway whose door is shut is
/// one its feet do not come to.)
fn begins(routes: &Routes, terrain: &Terrain, ask: &Ask, spent: &mut Spent) -> Vec<(Place, f32)> {
    let mut found = Vec::new();
    let Some((cx, cz)) = lattice_of(terrain, ask.from) else {
        return found;
    };
    for dz in -1..=1 {
        for dx in -1..=1 {
            let (ix, iz) = (cx + dx, cz + dz);
            if !has_a_tile(ix, iz) {
                continue;
            }
            let (tile, (lx, lz)) = tile_of(ix, iz);
            let (first, blocks) = routes.tile_blocks(tile);
            spent.blocks += blocks.len() as u32;
            for (k, b) in blocks.iter().enumerate() {
                if !b.holds(lx, lz) {
                    continue;
                }
                let block = first + k as u32;
                let place = Place { block, ix, iz };
                let there = routes.place_at(terrain, b, lx, lz);
                if (there.y - ask.from.y).abs() > STEP_UP + ON_IT.1 {
                    continue;
                }
                if take(routes, terrain, ask.from, place).is_some() {
                    found.push((place, ask.from.xz_distance_to(there)));
                }
            }
        }
    }
    found.truncate(STARTS_MOST);
    found
}

/// A step out of a block the search has taken: by which way out (its
/// number), from which place to which, out of which block, how far it had
/// walked by then, and which of its steps had brought it into the block (or
/// from which place it began there).
///
/// Once written it stays as it is, and a shorter way to the same way out is
/// a step of its own: others go on from this one, and what they came to was
/// reckoned from here.
#[derive(Debug, Clone, Copy)]
struct Came {
    way: u32,
    walked: f32,
    before: u32,
    from: u32,
    near: (i32, i32),
    far: (i32, i32),
}

/// In the heap: the least it can come to, and by which of its steps (or
/// `END`).
#[derive(Debug)]
struct At(f32, u32);

impl PartialEq for At {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for At {}

impl Ord for At {
    fn cmp(&self, other: &Self) -> Ordering {
        // The least first; of two the same, the lower number, so the answer
        // does not turn on the order the heap keeps them in.
        other
            .0
            .total_cmp(&self.0)
            .then_with(|| other.1.cmp(&self.1))
    }
}

impl PartialOrd for At {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The end of the route, in the heap.
const END: u32 = u32::MAX;
/// What `Came::before` is for the first place begun from; the next is one
/// more, and so on. (No search takes nearly so many steps.)
const BEGAN: u32 = u32::MAX - STARTS_MOST as u32;

struct Search<'a> {
    routes: &'a Routes,
    terrain: &'a Terrain,
    ask: &'a Ask,
    /// Whoever it is after, in lattice steps.
    toward: (f32, f32),
    /// How near them a route ends, and how far from them it may lead.
    within: f32,
    keeps: f32,
    ends: HashMap<u32, Vec<(i32, i32)>>,
    /// The steps it has taken, and of each way out it has taken the one that
    /// came to it the shortest way.
    came: Vec<Came>,
    shortest: HashMap<u32, u32>,
    heap: BinaryHeap<At>,
    /// The shortest way to an end so far: its length, how it came into the
    /// last block, and the place it ends on.
    best: Option<(f32, u32, Place)>,
}

impl Search<'_> {
    /// The least a walk from the lattice point `p` still has before it.
    fn left(&self, p: (i32, i32)) -> f32 {
        (off(p, self.ask.to) - self.within).max(0.0)
    }

    /// It stands on the lattice point `s` of block `block`, `walked` metres
    /// on, come there by `before`: the end, if this block holds one, and
    /// every way out of it.
    fn stand(&mut self, block: u32, s: (i32, i32), walked: f32, before: u32) {
        let nearest = self.ends.get(&block).and_then(|places| {
            places
                .iter()
                .map(|&p| (octile(s, p), p))
                .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        });
        if let Some((more, p)) = nearest {
            let whole = walked + more;
            if self.best.is_none_or(|(least, _, _)| whole < least - 1e-4) {
                let end = Place {
                    block,
                    ix: p.0,
                    iz: p.1,
                };
                self.best = Some((whole, before, end));
                self.heap.push(At(whole, END));
            }
        }
        let Some(b) = self.routes.block(block) else {
            return;
        };
        let (first, ways) = self.routes.ways_of(block);
        for (k, way) in ways.iter().enumerate() {
            let Some(to) = self.routes.block(way.to) else {
                continue;
            };
            let mut more = 0.0;
            if shut_now(self.terrain, to) {
                if !self.ask.opens_doors {
                    continue;
                }
                // (Once a door: a doorway may be more blocks than one.)
                if !shut_now(self.terrain, b) {
                    more = SHUT_DOOR_M;
                }
            }
            let (dx, dz) = WAYS[usize::from(way.way & 7)];
            let beyond = |near: (i32, i32)| (near.0 + dx, near.1 + dz);
            let within = |near| off(beyond(near), self.ask.to) <= self.keeps;
            let mut near = crossing(b, way, s, self.toward);
            if !within(near) {
                // Out of its leash by the shortest way: by the place nearest
                // them, where that is within it.
                near = place_nearest(b, way, self.toward);
                if !within(near) {
                    continue;
                }
            }
            let far = beyond(near);
            let walked = walked + octile(s, near) + step_len(way.way) + more;
            let id = first + k as u32;
            let by = self
                .shortest
                .get(&id)
                .and_then(|&n| self.came.get(n as usize));
            if by.is_some_and(|c| c.walked <= walked + 1e-4) {
                continue;
            }
            let step = self.came.len() as u32;
            self.came.push(Came {
                way: id,
                walked,
                before,
                from: block,
                near,
                far,
            });
            self.shortest.insert(id, step);
            self.heap.push(At(walked + self.left(far), step));
        }
    }
}

/// The route for `ask` over `routes`, the map of `terrain`, as the doors
/// stand; and what the search looked at.
pub fn find(routes: &Routes, terrain: &Terrain, ask: &Ask) -> (Result<Route, NoRoute>, Spent) {
    find_within(routes, terrain, ask, WAYS_MOST)
}

/// `find`, taking up `most` ways out at the most.
pub fn find_within(
    routes: &Routes,
    terrain: &Terrain,
    ask: &Ask,
    most: u32,
) -> (Result<Route, NoRoute>, Spent) {
    let mut spent = Spent::default();
    let found = search(routes, terrain, ask, most, &mut spent);
    (found, spent)
}

fn search(
    routes: &Routes,
    terrain: &Terrain,
    ask: &Ask,
    most: u32,
    spent: &mut Spent,
) -> Result<Route, NoRoute> {
    let a_length = |v: f32| v.is_finite() && v > 0.0;
    if !(a_length(ask.reach) && a_length(ask.leash)) {
        return Err(NoRoute::NobodyNear);
    }
    let closed = |b: &Block| !ask.opens_doors && shut_now(terrain, b);
    let ends = ends(routes, terrain, ask, &closed, spent);
    if ends.is_empty() {
        return Err(NoRoute::NobodyNear);
    }
    let begins = begins(routes, terrain, ask, spent);
    if begins.is_empty() {
        return Err(NoRoute::OffTheMap);
    }
    let mut search = Search {
        routes,
        terrain,
        ask,
        toward: ((ask.to.x - PHASE.0) / CELL, (ask.to.z - PHASE.1) / CELL),
        within: ask.reach * ENDS_WITHIN,
        keeps: ask.leash * KEEPS_WITHIN,
        ends,
        came: Vec::new(),
        shortest: HashMap::new(),
        heap: BinaryHeap::new(),
        best: None,
    };
    for (k, (place, walked)) in begins.iter().enumerate() {
        search.stand(place.block, place.at(), *walked, BEGAN + k as u32);
    }
    while let Some(At(_, step)) = search.heap.pop() {
        if step == END {
            break;
        }
        let Some(c) = search.came.get(step as usize).copied() else {
            continue;
        };
        let Some(way) = routes.way(c.way) else {
            continue;
        };
        // One come to by a shorter way since.
        if search.shortest.get(&c.way) != Some(&step) {
            continue;
        }
        // (Asked before it is counted: what a search is told it took up is
        // what it took up, never one more.)
        if spent.ways >= most {
            return Err(NoRoute::TooFar);
        }
        spent.ways += 1;
        search.stand(way.to, c.far, c.walked, step);
    }
    let Some((_, mut before, end)) = search.best else {
        return Err(NoRoute::NoWay);
    };
    // Back along the way it came.
    let mut corners = vec![end];
    while before < BEGAN {
        let Some(c) = search.came.get(before as usize) else {
            return Err(NoRoute::NoWay);
        };
        let Some(way) = routes.way(c.way) else {
            return Err(NoRoute::NoWay);
        };
        corners.push(Place {
            block: way.to,
            ix: c.far.0,
            iz: c.far.1,
        });
        corners.push(Place {
            block: c.from,
            ix: c.near.0,
            iz: c.near.1,
        });
        // (An earlier step than this one, always: so it comes to where it
        // began.)
        before = c.before;
    }
    let Some((began, _)) = begins.get((before - BEGAN) as usize) else {
        return Err(NoRoute::NoWay);
    };
    corners.push(*began);
    corners.reverse();
    corners.dedup();
    // What it is: legs inside a block and steps out of one, nowhere further
    // from whoever it is after than the creature keeps after anybody.
    let mut length = 0.0;
    for pair in corners.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let beside = a.ix.abs_diff(b.ix) <= 1 && a.iz.abs_diff(b.iz) <= 1;
        if a.block != b.block && !beside {
            return Err(NoRoute::NoWay);
        }
        length += octile(a.at(), b.at());
    }
    for corner in &corners {
        let Some(at) = pos_of(routes, terrain, *corner) else {
            return Err(NoRoute::NoWay);
        };
        if !(at.distance_to(ask.to) <= ask.leash * KEEPS_WITHIN_UP) {
            return Err(NoRoute::NoWay);
        }
    }
    Ok(Route { corners, length })
}

/// Where a creature is on a route: the place it stands on, the corner it is
/// making for, and the corner its leg began at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub at: Place,
    pub next: usize,
    leg: (i32, i32),
}

impl Route {
    /// On its first corner, making for the second.
    pub fn begin(&self) -> Option<Cursor> {
        let first = *self.corners.first()?;
        Some(Cursor {
            at: first,
            next: 1,
            leg: first.at(),
        })
    }

    /// Whether `cursor` has come to the last corner.
    pub fn ended(&self, cursor: &Cursor) -> bool {
        cursor.next >= self.corners.len()
    }

    /// How far it still is from where `cursor` stands to the last corner, as
    /// the lattice goes, metres over the ground plane.
    pub fn left(&self, cursor: &Cursor) -> f32 {
        let mut at = cursor.at;
        let mut left = 0.0;
        for corner in self.corners.iter().skip(cursor.next) {
            left += octile(at.at(), corner.at());
            at = *corner;
        }
        left
    }

    /// The step after the place `cursor` stands on: the place to step to.
    /// Where that is a corner step inside a block, which the feet may refuse,
    /// the straight step to take instead comes with it. `None` at the
    /// route's end.
    ///
    /// Inside a block the step is the one that leaves the creature nearest
    /// the straight line from where its leg began to the corner it is making
    /// for, of the steps that bring it nearer that corner: a corner step
    /// while it is not further off the line than a straight one, so the walk
    /// lies along the line to within half a lattice step.
    pub fn step(&self, cursor: &Cursor) -> Option<(Place, Option<Place>)> {
        let to = *self.corners.get(cursor.next)?;
        let at = cursor.at;
        if to.block != at.block {
            // The step of a way out: the corner is the place beyond it.
            return Some((to, None));
        }
        let (sx, sz) = ((to.ix - at.ix).signum(), (to.iz - at.iz).signum());
        let place = |dx: i32, dz: i32| Place {
            block: at.block,
            ix: at.ix + dx,
            iz: at.iz + dz,
        };
        if sx == 0 || sz == 0 {
            return Some((place(sx, sz), None));
        }
        // How far off the line the place a step ends on lies (twice the
        // area of the triangle it makes with the line: the same measure for
        // each of the three steps).
        let line = (
            i64::from(to.ix - cursor.leg.0),
            i64::from(to.iz - cursor.leg.1),
        );
        let off_line = |dx: i32, dz: i32| {
            let p = (
                i64::from(at.ix + dx - cursor.leg.0),
                i64::from(at.iz + dz - cursor.leg.1),
            );
            (p.0 * line.1 - p.1 * line.0).abs()
        };
        let (corner, along_x, along_z) = (off_line(sx, sz), off_line(sx, 0), off_line(0, sz));
        let straight = if along_x <= along_z {
            place(sx, 0)
        } else {
            place(0, sz)
        };
        if corner <= along_x.min(along_z) {
            Some((place(sx, sz), Some(straight)))
        } else {
            Some((straight, None))
        }
    }

    /// `cursor`, the step to `to` taken.
    pub fn stepped(&self, cursor: &mut Cursor, to: Place) {
        cursor.at = to;
        while self.corners.get(cursor.next) == Some(&to) {
            cursor.leg = to.at();
            cursor.next += 1;
        }
    }
}

/// How long the step from one place to the next is, metres over the ground
/// plane.
pub fn step_between(a: Place, b: Place) -> f32 {
    octile(a.at(), b.at())
}

#[cfg(test)]
mod tests {
    use super::super::make;
    use super::*;
    use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
    use std::sync::Arc;

    fn spot(x: f32, y: f32, z: f32) -> Vec3f {
        Vec3f { x, y, z }
    }

    /// A flat plate 32 m square with `prisms` on it, its doors shut, and its
    /// map.
    fn world(prisms: &[Prism]) -> (Terrain, Routes) {
        let t = Terrain::flat(8, 4.0, 0.0).with_obstacles(Arc::new(
            Obstacles::from_prisms(prisms).expect("good prisms"),
        ));
        let (routes, _) = make::make(&t, &|_, _| true, None, 2, &|_| {});
        (t, routes)
    }

    fn slab(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Prism {
        Prism {
            flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
            ..Prism::rect(x0, z0, x1, z1, base, top)
        }
    }

    fn ask(from: Vec3f, to: Vec3f) -> Ask {
        Ask {
            from,
            to,
            reach: 1.8,
            leash: 100.0,
            opens_doors: false,
        }
    }

    /// `route` walked by a creature's feet from `from`, as a chase walks it:
    /// where it ends and in how many steps, or the step its feet refused.
    fn walk(
        routes: &Routes,
        t: &Terrain,
        from: Vec3f,
        route: &Route,
    ) -> Result<(Vec3f, usize), (Place, Place)> {
        let mut cursor = route.begin().expect("a route has a first corner");
        let mut at = take(routes, t, from, cursor.at).ok_or((cursor.at, cursor.at))?;
        let mut steps = 0;
        while let Some((to, or)) = route.step(&cursor) {
            let (to, there) = match take(routes, t, at, to) {
                Some(there) => (to, there),
                None => {
                    let or = or.ok_or((cursor.at, to))?;
                    (or, take(routes, t, at, or).ok_or((cursor.at, or))?)
                }
            };
            assert!(
                (step_between(cursor.at, to) - at.xz_distance_to(there)).abs() < 1e-3,
                "a step is as long as it says"
            );
            at = there;
            route.stepped(&mut cursor, to);
            steps += 1;
            assert!(steps < 100_000, "a walk ends");
        }
        assert!(route.ended(&cursor) && route.left(&cursor) == 0.0);
        Ok((at, steps))
    }

    /// What every route is, whatever was asked.
    fn sound(routes: &Routes, t: &Terrain, asked: &Ask, route: &Route) {
        let first = pos_of(routes, t, route.corners[0]).expect("a place");
        assert!(
            first.xz_distance_to(asked.from) < CELL * 2.2,
            "it begins a step from the creature: {first:?}"
        );
        let last = pos_of(routes, t, *route.corners.last().expect("a corner")).expect("a place");
        assert!(
            last.distance_to(asked.to) <= asked.reach * ENDS_WITHIN + 1e-3,
            "it ends within reach: {last:?}"
        );
        let mut length = 0.0;
        for pair in route.corners.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert_ne!(a, b);
            if a.block != b.block {
                assert!(
                    a.ix.abs_diff(b.ix) <= 1 && a.iz.abs_diff(b.iz) <= 1,
                    "a step out of a block: {a:?} {b:?}"
                );
                let from = routes.block(a.block).expect("a block");
                let (_, (lx, lz)) = tile_of(a.ix, a.iz);
                assert!(
                    routes.ways_out(a.block).iter().any(|w| {
                        let (dx, dz) = WAYS[usize::from(w.way)];
                        w.to == b.block && w.takes(lx, lz) && (a.ix + dx, a.iz + dz) == b.at()
                    }),
                    "by a way out of {from:?}: {a:?} {b:?}"
                );
            }
            length += step_between(a, b);
        }
        assert!((length - route.length).abs() < 1e-3);
        for (k, corner) in route.corners.iter().enumerate() {
            let at = pos_of(routes, t, *corner).expect("a place");
            assert!(at.distance_to(asked.to) <= asked.leash);
            // (Where it stands is where it stands; from there on.)
            assert!(
                k == 0 || off(corner.at(), asked.to) <= asked.leash * KEEPS_WITHIN + CELL * 1.5,
                "{corner:?} is past its leash"
            );
        }
    }

    fn ground_block(tile: (i16, i16), x0: u16, z0: u16, x1: u16, z1: u16) -> Block {
        Block {
            tile,
            x0,
            z0,
            x1,
            z1,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        }
    }

    #[test]
    fn over_open_ground_a_route_is_the_straight_way() {
        let (t, routes) = world(&[]);
        let asked = ask(spot(-10.0, 0.0, -6.0), spot(9.0, 0.0, 5.0));
        let (found, spent) = find(&routes, &t, &asked);
        let route = found.expect("a route over an open plate");
        sound(&routes, &t, &asked, &route);
        let straight = asked.from.distance_to(asked.to) - asked.reach * ENDS_WITHIN;
        assert!(
            route.length > straight - 0.5 && route.length < straight * 1.09 + 0.5,
            "{} against {straight}",
            route.length
        );
        // The four tiles of the plate, a block or so each.
        assert!(spent.ways < 40, "{spent:?}");
        let (ended, steps) = walk(&routes, &t, asked.from, &route).expect("walked");
        assert!(ended.distance_to(asked.to) <= asked.reach * ENDS_WITHIN + 1e-3);
        assert!(steps > 60, "{steps}");
        // And the walk lies along the line: no further from it than a
        // lattice step, corner to corner.
        let mut cursor = route.begin().expect("a first corner");
        while let Some((to, _)) = route.step(&cursor) {
            let leg = (cursor.leg, route.corners[cursor.next].at());
            let (lx, lz) = ((leg.1 .0 - leg.0 .0) as f32, (leg.1 .1 - leg.0 .1) as f32);
            let (px, pz) = ((to.ix - leg.0 .0) as f32, (to.iz - leg.0 .1) as f32);
            let long = (lx * lx + lz * lz).sqrt();
            if to.block == cursor.at.block && long > 0.0 {
                assert!(
                    (px * lz - pz * lx).abs() / long <= 0.75,
                    "{to:?} off {leg:?}"
                );
            }
            route.stepped(&mut cursor, to);
        }
    }

    /// Out of a block by the place of the stretch that makes the way there
    /// and on the shortest: against every place of it, for ways out on each
    /// side of a block, to targets beyond them, beside them and behind.
    #[test]
    fn a_way_out_is_taken_where_the_whole_way_is_shortest() {
        let block = ground_block((0, 0), 100, 100, 160, 140);
        let stretch = |way: u8, from: (u16, u16), len: u16| Way {
            to: 1,
            way,
            from,
            len,
        };
        let ways = [
            stretch(0, (160, 105), 30),
            stretch(1, (100, 100), 41),
            stretch(2, (110, 140), 45),
            stretch(3, (101, 100), 8),
            stretch(4, (160, 140), 1),
        ];
        // As `octile`, to a target that is on no point of the lattice.
        let on = |a: (i32, i32), t: (f32, f32)| {
            let (dx, dz) = ((a.0 as f32 - t.0).abs(), (a.1 as f32 - t.1).abs());
            CELL * (dx.max(dz) + (std::f32::consts::SQRT_2 - 1.0) * dx.min(dz))
        };
        for way in ways {
            let (dx, dz) = WAYS[usize::from(way.way)];
            for s in (0..35).map(|k| (100 + 17 * k % 61, 100 + 11 * k % 41)) {
                for t in (0..60).map(|k| (37 * k % 260, 53 * k % 260)) {
                    let t = (t.0 as f32 + 0.3, t.1 as f32 + 0.6);
                    let whole = |p: (i32, i32)| octile(s, p) + on((p.0 + dx, p.1 + dz), t);
                    let taken = crossing(&block, &way, s, t);
                    let places = (0..i32::from(way.len)).map(|k| {
                        let (x, z) = (i32::from(way.from.0), i32::from(way.from.1));
                        if way.way >= 2 {
                            (x + k, z)
                        } else {
                            (x, z + k)
                        }
                    });
                    assert!(places.clone().any(|p| p == taken), "{way:?}: {taken:?}");
                    let least = places.map(whole).fold(f32::MAX, f32::min);
                    // (Within a lattice step of the best of them.)
                    assert!(
                        whole(taken) <= least + CELL,
                        "{way:?} from {s:?} to {t:?}: {taken:?}, {} for {least}",
                        whole(taken)
                    );
                }
            }
        }
    }

    /// The same question, the same answer.
    #[test]
    fn a_route_is_the_same_whenever_it_is_asked() {
        let (t, routes) = world(&[
            Prism::rect(-0.3, -16.0, 0.3, 4.0, 0.0, 3.0),
            Prism::rect(-9.0, 6.0, -5.0, 9.0, 0.0, 3.0),
        ]);
        let asked = ask(spot(-11.3, 0.0, -9.2), spot(10.1, 0.0, -8.4));
        let first = find(&routes, &t, &asked);
        for _ in 0..4 {
            assert_eq!(find(&routes, &t, &asked), first);
        }
        sound(&routes, &t, &asked, first.0.as_ref().expect("a route"));
    }

    #[test]
    fn a_route_goes_round_a_wall_by_its_end() {
        // A wall from the plate's north edge to z = 4.
        let (t, routes) = world(&[Prism::rect(-0.3, -16.0, 0.3, 4.0, 0.0, 3.0)]);
        let asked = ask(spot(-6.0, 0.0, -5.0), spot(6.0, 0.0, -5.0));
        let (found, _) = find(&routes, &t, &asked);
        let route = found.expect("round the end of the wall");
        sound(&routes, &t, &asked, &route);
        // To the wall's end and back: some nine metres each way, twelve
        // across, less what its reach saves it.
        assert!(
            route.length > 20.0 && route.length < 26.0,
            "{}",
            route.length
        );
        assert!(
            route
                .corners
                .iter()
                .any(|c| point(c.ix, c.iz).1 > 4.3 && point(c.ix, c.iz).0.abs() < 1.0),
            "past the wall's end: {:?}",
            route.corners
        );
        let (ended, _) = walk(&routes, &t, asked.from, &route).expect("walked");
        assert!(ended.distance_to(asked.to) <= asked.reach * ENDS_WITHIN + 1e-3);
    }

    #[test]
    fn a_wall_from_edge_to_edge_is_no_way() {
        let (t, routes) = world(&[Prism::rect(-0.3, -16.0, 0.3, 16.0, 0.0, 3.0)]);
        let asked = ask(spot(-6.0, 0.0, -5.0), spot(6.0, 0.0, -5.0));
        let (found, spent) = find(&routes, &t, &asked);
        assert_eq!(found, Err(NoRoute::NoWay));
        assert!(spent.ways > 0 && spent.ways < WAYS_MOST);
        // Whoever stands against the wall on the far side is in reach
        // through it, and that is where the route ends: a creature strikes
        // whoever is in its reach, wall or no wall (`Entity::tick_chase`).
        let asked = ask(spot(-6.0, 0.0, -5.0), spot(0.75, 0.0, -5.0));
        let route = find(&routes, &t, &asked).0.expect("to the wall");
        sound(&routes, &t, &asked, &route);
        assert!(route.corners.iter().all(|c| point(c.ix, c.iz).0 < 0.0));
    }

    /// Rule (c): nowhere further from whoever it is after than nine tenths
    /// of the creature's leash.
    #[test]
    fn a_route_keeps_within_the_leash() {
        let (t, routes) = world(&[Prism::rect(-0.3, -16.0, 0.3, 4.0, 0.0, 3.0)]);
        // The wall's end is some eleven metres from the target.
        let short = Ask {
            leash: 11.0,
            ..ask(spot(-6.0, 0.0, -5.0), spot(6.0, 0.0, -5.0))
        };
        assert_eq!(find(&routes, &t, &short).0, Err(NoRoute::NoWay));
        let long = Ask {
            leash: 16.0,
            ..short
        };
        let route = find(&routes, &t, &long).0.expect("within sixteen metres");
        sound(&routes, &t, &long, &route);
        // A creature further from them than its leash to begin with has no
        // route at all (and its chase has dropped them).
        let far = Ask {
            leash: 9.0,
            ..short
        };
        assert_eq!(find(&routes, &t, &far).0, Err(NoRoute::NoWay));
        // And a leash or a reach that is no length finds nothing.
        for (reach, leash) in [(f32::NAN, 30.0), (1.8, f32::NAN), (0.0, 30.0), (1.8, -1.0)] {
            let none = Ask {
                reach,
                leash,
                ..short
            };
            assert_eq!(find(&routes, &t, &none).0, Err(NoRoute::NobodyNear));
        }
    }

    /// A room with one door in its west wall (`make.rs`'s).
    fn room() -> (Terrain, Routes) {
        world(&[
            Prism::rect(3.8, 3.8, 4.2, 7.3, 0.0, 3.0),
            Prism::rect(3.8, 8.7, 4.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 11.8, 12.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 3.8, 12.2, 4.2, 0.0, 3.0),
            Prism::rect(11.8, 3.8, 12.2, 12.2, 0.0, 3.0),
            Prism::door(3.9, 7.3, 4.1, 8.7, 0.0, 2.2),
        ])
    }

    /// Rule (d): through no doorway whose door is shut to it.
    #[test]
    fn a_shut_door_is_a_way_only_to_one_that_opens_doors() {
        let (t, routes) = room();
        let animal = ask(spot(-3.0, 0.0, 2.0), spot(8.0, 0.0, 9.0));
        let opener = Ask {
            opens_doors: true,
            ..animal
        };
        assert!(!t.obstacles().is_open(0));
        assert_eq!(find(&routes, &t, &animal).0, Err(NoRoute::NoWay));
        let route = find(&routes, &t, &opener).0.expect("by the door");
        sound(&routes, &t, &opener, &route);
        let in_the_doorway = |routes: &Routes, route: &Route| {
            route
                .corners
                .iter()
                .any(|c| routes.block(c.block).is_some_and(|b| b.doors[0] == 0))
        };
        assert!(in_the_doorway(&routes, &route));
        // Shut, the leaf stops its feet: it stands at the door.
        let (stopped_at, _) = walk(&routes, &t, opener.from, &route).expect_err("the leaf");
        let before_the_door = pos_of(&routes, &t, stopped_at).expect("a place");
        assert!(
            before_the_door.xz_distance_to(spot(4.0, 0.0, 8.0)) < 1.2,
            "{before_the_door:?}"
        );
        // Open, both go in by it.
        assert!(t.obstacles().set_open(0, true));
        for asked in [animal, opener] {
            let route = find(&routes, &t, &asked).0.expect("by the open door");
            sound(&routes, &t, &asked, &route);
            assert!(in_the_doorway(&routes, &route));
            let (ended, _) = walk(&routes, &t, asked.from, &route).expect("walked");
            assert!(ended.distance_to(asked.to) <= asked.reach * ENDS_WITHIN + 1e-3);
        }
        // A shut door costs one that opens doors a little, and is its way
        // all the same where the way round is longer than that: a room open
        // to the east, and somebody just inside its west door.
        let (t, routes) = world(&[
            Prism::rect(3.8, 3.8, 4.2, 7.3, 0.0, 3.0),
            Prism::rect(3.8, 8.7, 4.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 11.8, 12.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 3.8, 12.2, 4.2, 0.0, 3.0),
            Prism::door(3.9, 7.3, 4.1, 8.7, 0.0, 2.2),
        ]);
        let near_the_door = Ask {
            opens_doors: true,
            ..ask(spot(2.0, 0.0, 8.0), spot(6.0, 0.0, 8.0))
        };
        let route = find(&routes, &t, &near_the_door).0.expect("a route");
        assert!(
            in_the_doorway(&routes, &route),
            "the door is much the nearer"
        );
        // Where a gap in the wall is a metre further than its door, it is
        // the way as long as the door is shut, and the door when it is open.
        let (t, routes) = world(&[
            Prism::rect(-0.2, -16.0, 0.2, -0.7, 0.0, 3.0),
            Prism::door(-0.1, -0.7, 0.1, 0.7, 0.0, 2.2),
            Prism::rect(-0.2, 0.7, 0.2, 2.6, 0.0, 3.0),
            Prism::rect(-0.2, 4.6, 0.2, 16.0, 0.0, 3.0),
        ]);
        let across = Ask {
            opens_doors: true,
            ..ask(spot(-5.0, 0.0, 1.0), spot(5.0, 0.0, 1.0))
        };
        for (open, by_the_door) in [(false, false), (true, true)] {
            t.obstacles().set_open(0, open);
            let route = find(&routes, &t, &across).0.expect("a route");
            sound(&routes, &t, &across, &route);
            assert_eq!(in_the_doorway(&routes, &route), by_the_door, "open {open}");
        }
    }

    /// Where the shortest way leads out of the leash and a longer one does
    /// not, the longer one is its way.
    #[test]
    fn a_longer_way_within_the_leash_is_the_way() {
        // A wall between them that ends in the south, far from the target,
        // with a gap beside the target; and a fence across the creature's
        // side of it, to be gone round to come to the gap.
        let (t, routes) = world(&[
            Prism::rect(-0.2, -5.2, 0.2, 9.5, 0.0, 3.0),
            Prism::rect(-0.2, -16.0, 0.2, -6.8, 0.0, 3.0),
            Prism::rect(-9.0, -0.2, -0.2, 0.2, 0.0, 3.0),
        ]);
        let far = Ask {
            leash: 40.0,
            ..ask(spot(-2.0, 0.0, 6.0), spot(2.0, 0.0, -6.0))
        };
        let near = Ask { leash: 15.0, ..far };
        let furthest = |asked: &Ask| {
            let route = find(&routes, &t, asked).0.expect("a route");
            sound(&routes, &t, asked, &route);
            let (ended, _) = walk(&routes, &t, asked.from, &route).expect("walked");
            assert!(ended.distance_to(asked.to) <= asked.reach * ENDS_WITHIN + 1e-3);
            let off = route.corners.iter().map(|c| off(c.at(), asked.to));
            (route.length, off.fold(0.0, f32::max))
        };
        let (by_the_end, by_the_gap) = (furthest(&far), furthest(&near));
        assert!(by_the_end.1 > 15.5, "{by_the_end:?}");
        assert!(by_the_gap.1 <= 15.0 * KEEPS_WITHIN + CELL, "{by_the_gap:?}");
        assert!(by_the_gap.0 > by_the_end.0 + 1.0);
    }

    /// The leash is a length in three dimensions, as a chase measures it: a
    /// way that keeps within it on the map and not up the hill is none.
    #[test]
    fn a_way_past_the_leash_by_its_height_is_no_way() {
        // Level at 0 west of x = -4 and at 5 m east of x = 4, a slope
        // between that anybody walks up.
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| (0..=8).map(|ix| (2.5 * (ix as f32 - 3.0)).clamp(0.0, 5.0)))
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground");
        let (routes, _) = make::make(&t, &|_, _| true, None, 2, &|_| {});
        let up = |leash: f32| Ask {
            leash,
            ..ask(spot(-4.4, 0.0, 2.0), spot(4.6, 5.0, 2.0))
        };
        // Nine metres off as the map lies, ten and three tenths as they are.
        let route = find(&routes, &t, &up(16.0)).0.expect("up the slope");
        sound(&routes, &t, &up(16.0), &route);
        assert_eq!(find(&routes, &t, &up(10.2)).0, Err(NoRoute::NoWay));
    }

    /// A body against a wall stands off the lattice, and the lattice point
    /// nearest it may be one where nobody fits.
    #[test]
    fn a_body_against_a_wall_begins_on_the_place_beside_it() {
        // A wall whose face a body comes to within four centimetres of a
        // lattice line: the body stands free at x = -0.80, and the lattice
        // point nearest it, at x = -0.73, is three centimetres too near the
        // wall for anybody.
        let (t, routes) = world(&[Prism::rect(-0.36, -16.0, 0.24, 4.0, 0.0, 3.0)]);
        let body = spot(-0.80, 0.0, -5.0);
        assert!(t.obstacles().is_free_at(
            crate::world::obstacles::P2::of(body),
            crate::world::obstacles::BODY_RADIUS,
            crate::world::obstacles::Span::on_foot(0.0),
        ));
        let nearest = super::super::on(body.x, body.z);
        assert_eq!(
            routes.at_floor(nearest.0, nearest.1, super::super::Floor::Ground),
            None
        );
        assert_eq!(routes.locate(&t, body), None);
        let asked = ask(body, spot(6.0, 0.0, -5.0));
        let route = find(&routes, &t, &asked)
            .0
            .expect("a route from beside the wall");
        sound(&routes, &t, &asked, &route);
        let (ended, _) = walk(&routes, &t, asked.from, &route).expect("walked");
        assert!(ended.distance_to(asked.to) <= asked.reach * ENDS_WITHIN + 1e-3);
        // In the wall, or in the air, there is nowhere to begin.
        for nowhere in [spot(0.0, 0.0, -5.0), spot(-6.0, 3.0, -5.0)] {
            let asked = ask(nowhere, spot(6.0, 0.0, -5.0));
            assert_eq!(find(&routes, &t, &asked).0, Err(NoRoute::OffTheMap));
        }
    }

    /// A step is to the place it ends on. The place over it or under it, on
    /// another floor of the same spot, it does not come to.
    #[test]
    fn a_step_to_another_floor_is_none() {
        // A stair up to a deck to walk under.
        let mut prisms: Vec<Prism> = (0..6)
            .map(|k| {
                let x = -8.6 + 0.6 * k as f32;
                slab(x, -1.0, x + 0.6, 1.0, 0.0, 0.4 * (k + 1) as f32)
            })
            .collect();
        prisms.push(slab(-5.0, -1.0, 6.0, 1.0, 2.2, 2.4));
        let (t, routes) = world(&prisms);
        let place = |y: f32, on: i32| {
            let there = spot(1.0, y, 0.0);
            let (ix, iz) = lattice_of(&t, there).expect("on the plate");
            let block = routes.locate(&t, there).expect("a floor there");
            Place {
                block,
                ix: ix + on,
                iz,
            }
        };
        for (y, other) in [(0.0, 2.4), (2.4, 0.0)] {
            let body = pos_of(&routes, &t, place(y, 0)).expect("a place");
            assert!((body.y - y).abs() < 1e-3);
            let beside = take(&routes, &t, body, place(y, 1)).expect("a step");
            assert!((beside.y - y).abs() < 1e-3);
            assert!(pos_of(&routes, &t, place(other, 1)).is_some());
            assert!(take(&routes, &t, body, place(other, 1)).is_none());
        }
    }

    /// A body close by a corner: the place across the corner may be the one
    /// nearest its way and one its feet do not come to in a clean step. The
    /// route begins on one they do.
    #[test]
    fn a_route_begins_where_a_step_of_its_feet_comes() {
        let mut bodies = 0;
        for k in 0..5 {
            let (x, z) = (-1.03 + 0.043 * k as f32, 1.07 - 0.057 * k as f32);
            let (t, routes) = world(&[Prism::rect(-16.0, -16.0, x, z, 0.0, 3.0)]);
            for deg in (0..=90).step_by(3) {
                let (sin, cos) = (deg as f32).to_radians().sin_cos();
                let body = spot(x + 0.405 * cos, 0.0, z + 0.405 * sin);
                for to in [spot(x + 0.6, 0.0, -9.0), spot(-9.0, 0.0, z + 0.6)] {
                    let asked = ask(body, to);
                    let route = find(&routes, &t, &asked).0.expect("along the wall");
                    sound(&routes, &t, &asked, &route);
                    if let Err(at) = walk(&routes, &t, body, &route) {
                        panic!("corner {k}, {deg} degrees, to {to:?}: refused at {at:?}");
                    }
                    bodies += 1;
                }
            }
        }
        assert_eq!(bodies, 310);
    }

    /// Somebody on a crate too high to step onto is struck from the ground
    /// beside it, where that is within reach; on a higher one nobody is near.
    #[test]
    fn somebody_on_a_perch_is_come_to_where_they_are_in_reach() {
        let (t, routes) = world(&[slab(4.5, -0.5, 5.5, 0.5, 0.0, 1.2)]);
        let asked = ask(spot(-8.0, 0.0, 3.0), spot(5.0, 1.2, 0.0));
        let route = find(&routes, &t, &asked)
            .0
            .expect("to the foot of the crate");
        sound(&routes, &t, &asked, &route);
        let (ended, _) = walk(&routes, &t, asked.from, &route).expect("walked");
        assert!(ended.y.abs() < 0.01, "on the ground: {ended:?}");
        // On a crate three metres high nobody is near: nothing leads up to
        // its top, which is no place of the map, and the ground at its foot
        // is out of reach of whoever stands up there.
        let (t, routes) = world(&[slab(4.5, -0.5, 5.5, 0.5, 0.0, 3.0)]);
        let asked = ask(spot(-8.0, 0.0, 3.0), spot(5.0, 3.0, 0.0));
        assert_eq!(routes.locate(&t, asked.to), None);
        assert_eq!(find(&routes, &t, &asked).0, Err(NoRoute::NobodyNear));
    }

    /// Somebody at the top of a cliff stands on a place of the map, and no
    /// way of it leads up the face or down it: no route either way.
    #[test]
    fn up_a_cliff_or_down_one_is_no_way() {
        // Low ground west of x = -4, a plateau ten metres up east of x = 0
        // (`make.rs`'s cliff).
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| (0..=8).map(|ix| if ix >= 4 { 10.0 } else { 0.0 }))
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground");
        let (routes, _) = make::make(&t, &|_, _| true, None, 2, &|_| {});
        let (below, above) = (spot(-9.0, 0.0, 2.0), spot(6.0, 10.0, 2.0));
        assert!(routes.locate(&t, below).is_some() && routes.locate(&t, above).is_some());
        let leash = Ask {
            leash: 60.0,
            ..ask(below, above)
        };
        assert_eq!(find(&routes, &t, &leash).0, Err(NoRoute::NoWay));
        let down = Ask {
            leash: 60.0,
            ..ask(above, below)
        };
        assert_eq!(find(&routes, &t, &down).0, Err(NoRoute::NoWay));
        // Along the top it is a way like any other.
        let along = ask(above, spot(9.0, 10.0, -8.0));
        let route = find(&routes, &t, &along).0.expect("along the plateau");
        sound(&routes, &t, &along, &route);
    }

    /// Up a stair to somebody on a deck, and down again: by the stair, or
    /// off the deck's edge where that is the shorter (a step down that is
    /// not taken back up is a way out all the same).
    #[test]
    fn a_route_climbs_a_stair_and_comes_down_off_a_deck() {
        let mut prisms: Vec<Prism> = (0..6)
            .map(|k| {
                let x = -8.6 + 0.6 * k as f32;
                slab(x, -1.0, x + 0.6, 1.0, 0.0, 0.4 * (k + 1) as f32)
            })
            .collect();
        prisms.push(slab(-5.0, -1.0, 6.0, 1.0, 2.2, 2.4));
        let (t, routes) = world(&prisms);
        let up = ask(spot(3.0, 0.0, 6.0), spot(4.0, 2.4, 0.0));
        let route = find(&routes, &t, &up).0.expect("up the stair");
        sound(&routes, &t, &up, &route);
        let (ended, _) = walk(&routes, &t, up.from, &route).expect("walked");
        assert!((ended.y - 2.4).abs() < 0.01, "on the deck: {ended:?}");
        assert!(route.length > 14.0, "round by the stair: {}", route.length);
        let down = ask(spot(4.0, 2.4, 0.0), spot(3.0, 0.0, 6.0));
        let route = find(&routes, &t, &down).0.expect("down");
        sound(&routes, &t, &down, &route);
        let (ended, _) = walk(&routes, &t, down.from, &route).expect("walked");
        assert!(ended.y.abs() < 0.01, "on the ground: {ended:?}");
        assert!(route.length < 8.0, "off the edge: {}", route.length);
    }

    #[test]
    fn a_search_stops_at_its_budget() {
        let (t, routes) = world(&[Prism::rect(-0.3, -16.0, 0.3, 4.0, 0.0, 3.0)]);
        let asked = ask(spot(-6.0, 0.0, -5.0), spot(6.0, 0.0, -5.0));
        let (found, spent) = find(&routes, &t, &asked);
        assert!(found.is_ok());
        assert!(spent.ways > 2, "{spent:?}");
        let (found, short) = find_within(&routes, &t, &asked, 2);
        assert_eq!(found, Err(NoRoute::TooFar));
        assert_eq!(
            short.ways, 2,
            "what it took up, and not the one it would have"
        );
        let (found, none) = find_within(&routes, &t, &asked, 0);
        assert_eq!((found, none.ways), (Err(NoRoute::TooFar), 0));
        // With what it needed it finds what it found.
        assert!(find_within(&routes, &t, &asked, spent.ways).0.is_ok());
    }

    /// The boxes the search looks in for where it begins and ends are laid
    /// in each tile's own numbers, whichever side of the plate's middle the
    /// tile lies (`Routes::near`'s lesson): two blocks side by side across a
    /// tile's edge, far out in each quarter of a wide plate.
    #[test]
    fn a_route_is_found_wherever_on_the_plate_its_tiles_lie() {
        let t = Terrain::flat(64, 8.0, 0.0);
        let last = (TILE - 1) as u16;
        for (tx, tz) in [(2i16, 2i16), (-3, 2), (2, -3), (-3, -3), (-1, -1), (0, 0)] {
            let blocks = vec![
                ground_block((tx, tz), 280, 100, last, 140),
                ground_block((tx + 1, tz), 0, 100, 40, 140),
            ];
            let ways = vec![
                vec![Way {
                    to: 1,
                    way: 0,
                    from: (last, 100),
                    len: 41,
                }],
                vec![Way {
                    to: 0,
                    way: 1,
                    from: (0, 100),
                    len: 41,
                }],
            ];
            let routes = Routes::from_parts(blocks, ways);
            assert_eq!(routes.check(), Ok(()));
            let edge = point(i32::from(tx + 1) * TILE, i32::from(tz) * TILE + 120);
            for (from, to) in [(-5.3, 4.1), (4.4, -5.2)] {
                let asked = ask(
                    spot(edge.0 + from, 0.0, edge.1 + 1.3),
                    spot(edge.0 + to, 0.0, edge.1 - 2.2),
                );
                let route = find(&routes, &t, &asked)
                    .0
                    .unwrap_or_else(|why| panic!("tile ({tx}, {tz}), {from} to {to}: {why:?}"));
                sound(&routes, &t, &asked, &route);
                let (ended, _) = walk(&routes, &t, asked.from, &route).expect("walked");
                assert!(ended.distance_to(asked.to) <= asked.reach * ENDS_WITHIN + 1e-3);
            }
        }
    }

    /// The least any way over the map comes to for `ask`, by looking at
    /// every one of them: what a search that stops when it is sure must find.
    fn the_least(routes: &Routes, t: &Terrain, ask: &Ask) -> Option<f32> {
        let mut none = Spent::default();
        let closed = |b: &Block| !ask.opens_doors && shut_now(t, b);
        let mut all = Search {
            routes,
            terrain: t,
            ask,
            toward: ((ask.to.x - PHASE.0) / CELL, (ask.to.z - PHASE.1) / CELL),
            within: ask.reach * ENDS_WITHIN,
            keeps: ask.leash * KEEPS_WITHIN,
            ends: ends(routes, t, ask, &closed, &mut none),
            came: Vec::new(),
            shortest: HashMap::new(),
            heap: BinaryHeap::new(),
            best: None,
        };
        for (k, (place, walked)) in begins(routes, t, ask, &mut none).iter().enumerate() {
            all.stand(place.block, place.at(), *walked, BEGAN + k as u32);
        }
        while let Some(At(_, step)) = all.heap.pop() {
            if let Some(c) = all.came.get(step as usize).copied() {
                let to = routes.way(c.way).expect("a way out").to;
                all.stand(to, c.far, c.walked, step);
                assert!(all.came.len() < 100_000, "it ends");
            }
        }
        all.best.map(|(least, _, _)| least)
    }

    /// Every way the map has between two places is found, and nothing else:
    /// against a flood of the blocks by their ways out, on a ground with
    /// walls, a room with a door, a crate and a stair up to a deck, from
    /// spots all over it to spots all over it. And every route found is one
    /// a creature's feet walk to its end.
    #[test]
    fn a_route_is_found_wherever_the_map_has_a_way_and_is_walked() {
        let mut prisms = vec![
            // A long wall with one gap, a short one, a pillar, a crate.
            Prism::rect(-15.9, -4.2, -6.0, -3.8, 0.0, 3.0),
            Prism::rect(-4.6, -4.2, 2.0, -3.8, 0.0, 3.0),
            Prism::rect(-12.0, 5.0, -11.6, 14.0, 0.0, 3.0),
            Prism::rect(-3.0, -11.0, -1.5, -9.5, 0.0, 3.0),
            slab(-9.0, -12.0, -8.0, -11.0, 0.0, 1.2),
            // A room with a door in its west wall.
            Prism::rect(3.8, 3.8, 4.2, 7.3, 0.0, 3.0),
            Prism::rect(3.8, 8.7, 4.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 11.8, 12.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 3.8, 12.2, 4.2, 0.0, 3.0),
            Prism::rect(11.8, 3.8, 12.2, 12.2, 0.0, 3.0),
            Prism::door(3.9, 7.3, 4.1, 8.7, 0.0, 2.2),
        ];
        // A stair up to a deck, in the north-east.
        prisms.extend((0..6).map(|k| {
            let x = 3.4 + 0.6 * k as f32;
            slab(x, -13.0, x + 0.6, -11.0, 0.0, 0.4 * (k + 1) as f32)
        }));
        prisms.push(slab(7.0, -13.0, 14.0, -11.0, 2.2, 2.4));
        let (t, routes) = world(&prisms);
        // The blocks a walk comes to from `from`, by the ways out, through
        // the doorways open to it.
        let flood = |from: &[u32], opens: bool| {
            let mut seen = vec![false; routes.block_count()];
            let mut stack: Vec<u32> = from.to_vec();
            for &b in from {
                seen[b as usize] = true;
            }
            while let Some(b) = stack.pop() {
                for way in routes.ways_out(b) {
                    let to = routes.block(way.to).expect("a block");
                    let shut = to
                        .doors
                        .iter()
                        .any(|&d| d != NO_DOOR && !t.obstacles().is_open(d));
                    if (shut && !opens) || seen[way.to as usize] {
                        continue;
                    }
                    seen[way.to as usize] = true;
                    stack.push(way.to);
                }
            }
            seen
        };
        let spots: Vec<Vec3f> = (0..7)
            .flat_map(|kx| (0..7).map(move |kz| (kx, kz)))
            .flat_map(|(kx, kz)| {
                let (x, z) = (-14.3 + 4.63 * kx as f32, -14.1 + 4.71 * kz as f32);
                [spot(x, 0.0, z), spot(x, 2.4, z)]
            })
            .collect();
        let (mut asked_for, mut found, mut walked_steps) = (0, 0, 0);
        let mut longer = 0;
        for (door_open, opens) in [(false, false), (false, true), (true, false)] {
            t.obstacles().set_open(0, door_open);
            for (i, from) in spots.iter().enumerate() {
                // (Every eleventh pair: some nine hundred questions a round.)
                for to in spots.iter().skip(i % 11).step_by(11) {
                    let asked = Ask {
                        opens_doors: opens,
                        ..ask(*from, *to)
                    };
                    asked_for += 1;
                    let (answer, spent) = find(&routes, &t, &asked);
                    assert!(spent.ways <= WAYS_MOST);
                    let mut none = Spent::default();
                    let shut = |b: &Block| {
                        b.doors
                            .iter()
                            .any(|&d| d != NO_DOOR && !t.obstacles().is_open(d))
                    };
                    let closed = |b: &Block| !opens && shut(b);
                    let begins = begins(&routes, &t, &asked, &mut none);
                    let ends = ends(&routes, &t, &asked, &closed, &mut none);
                    let from_blocks: Vec<u32> = begins.iter().map(|(p, _)| p.block).collect();
                    let reached = flood(&from_blocks, opens);
                    let a_way = ends.keys().any(|b| reached[*b as usize]);
                    match answer {
                        Ok(route) => {
                            assert!(a_way, "{asked:?}: a route where the map has no way");
                            sound(&routes, &t, &asked, &route);
                            found += 1;
                            // And there is none that is shorter by more than a
                            // twentieth, and hardly ever one at all.
                            let first = pos_of(&routes, &t, route.corners[0]).expect("a place");
                            let in_one = |c: &Place| routes.block(c.block).is_some_and(shut);
                            let shut_doors = route
                                .corners
                                .windows(2)
                                .filter(|pair| !in_one(&pair[0]) && in_one(&pair[1]))
                                .count();
                            let whole = route.length
                                + asked.from.xz_distance_to(first)
                                + SHUT_DOOR_M * shut_doors as f32;
                            let least = the_least(&routes, &t, &asked).expect("a way");
                            assert!(
                                whole > least - 0.01 && whole < least * 1.05,
                                "{asked:?}: {whole} for {least}"
                            );
                            longer += u32::from(whole > least * 1.01);
                            // Walked, with the doors it opens opened for it.
                            if opens {
                                t.obstacles().set_open(0, true);
                            }
                            let (ended, steps) = walk(&routes, &t, asked.from, &route)
                                .unwrap_or_else(|at| panic!("{asked:?}: refused at {at:?}"));
                            t.obstacles().set_open(0, door_open);
                            assert!(
                                ended.distance_to(asked.to) <= asked.reach * ENDS_WITHIN + 1e-3
                            );
                            walked_steps += steps;
                        }
                        Err(NoRoute::NoWay) => {
                            assert!(!a_way, "{asked:?}: no route where the map has a way")
                        }
                        Err(NoRoute::OffTheMap) => assert!(begins.is_empty(), "{asked:?}"),
                        Err(NoRoute::NobodyNear) => assert!(ends.is_empty(), "{asked:?}"),
                        Err(NoRoute::TooFar) => panic!("{asked:?}: too far on a small plate"),
                    }
                }
            }
        }
        t.obstacles().set_open(0, false);
        assert!(
            asked_for > 2_000 && found > asked_for / 6 && found < asked_for,
            "{found} of {asked_for}"
        );
        assert!(walked_steps > 20_000, "{walked_steps}");
        // (Of the ways to one way out it follows the shortest, wherever along
        // the stretch that came out: now and then another place of it would
        // have been the better one to go on from.)
        assert!(longer * 20 < found, "{longer} of {found} are longer");
    }
}
