//! Making the route map (`routes.rs`): the flood, the blocks, the ways out.
//!
//! **The flood.** A tile at a time, on every core. A standing place is a
//! lattice point and a floor of it. From each place the eight steps to its
//! neighbours are asked of a land creature's own feet (`entity::feet_step`,
//! the very code a chase takes its steps with), every door standing open;
//! a step taken clean that ends on the next lattice point is a link, and
//! where it ends is a place. The flood begins from every lattice point of
//! the ground an animal may be put on, on the floor a body put there comes
//! to rest on, so it reaches whatever a creature that began there walks to
//! by clean steps: up stairs, over bridges, into rooms. (Not what only the
//! slide off the edge of a solid more than a step high comes to, which is
//! no clean step: `routes.rs`.)
//!
//! **Faces.** Nothing of the map stands on a face (ground steeper than the
//! slope rule lets anybody up): every step on one leads only down, so each
//! place of a face would be a block of its own, and a creature on a face is
//! on its way down it and asks for no route. The feet do go down a face,
//! and so does the flood. Where a step from a place ends on a face, the
//! flood walks on down it from lattice point to lattice point, by steps of
//! the feet that do not rise (`Flood::go_down`), and wherever that walk comes
//! off the face onto a floor where a body stands, that is a place, flooded
//! on from. So the ground at the foot of a cliff is in the map wherever
//! such a walk from the top comes down to it, and a map begun below a cliff
//! does not hold the top. No way out leads down a face.
//!
//! That walk goes by the lattice's eight steps. A creature's feet go across
//! a face by any straight step that does not rise, slantwise too, and no
//! run of lattice steps stands in for a slant that lies between the level
//! line and the first of the eight ways that does not rise: one of them
//! would have to. So a ledge that only such a slant across a face comes to,
//! off to one side of where the feet came onto it and little lower, is not
//! in the map (the fourth read of 2026-12-29). A creature there has no
//! place, and does as it does with no map.
//!
//! Only down: where two faces meet in a crest, the feet's own step across
//! the crest ends a little higher than it began (it is the last step over a
//! cliff's edge, which `Terrain::slope_ok` lets through on purpose), and feet
//! that zigzag across such a crest climb it. A player's body slides off a
//! face and never stands there to try; a creature's feet would climb it if
//! anything ever led them that way, and nothing does. A flood that took
//! those steps went up every such crest into the mountains, nine blocks in
//! ten of it single places on cliffs (measured on the valley, 2026-12-29:
//! 15.6 million blocks).
//!
//! (Until the third read of 2026-12-29 the map was kept instead to a bound
//! read off the ground's own triangles: the ground a walk comes to from
//! where an animal may be put. Each reading of the triangles was wrong
//! somewhere. By their middles it left out the ground beyond a pass between
//! two shoulders, and took the far side of a plain ridge for ground a walk
//! comes to. By the height a walk came onto each face at, it went along the
//! cliffs round the valley a face at a time, never rising, as no creature's
//! feet do, and held the mountains: 91% of the plate, where an animal may be
//! put on 52%. The feet's own steps need no reading: on a face a step into
//! the cliff rises, and is not taken.)
//!
//! **Tiles.** A step out of a tile is kept as an exit. When a tile's exits
//! arrive at places its neighbour did not reach from its own ground (the
//! wall walk between two towers, the foot of a cliff), the neighbour is
//! flooded again with those places to begin from as well, round after round
//! until no flood steps anywhere new. A walk down a face that goes on into
//! the next tile is handed on the same way. What comes out is what one flood
//! of the whole zone would give, in the memory of a few tiles.
//!
//! **Blocks.** Each tile's places are cut into rectangles in which every
//! place steps both ways to its neighbours, all on the bare ground or all on
//! one floor, and all in the same doorways or in none: a block never has a
//! door's leaf across it. **Ways out** are the runs of steps side by side
//! from one block into another, and the corner steps between blocks that
//! share no border.

use super::{
    band, floor_at, point, tile_of, top_of_band, Block, Floor, Routes, Way, ARRIVES_WITHIN, BACK,
    CELL, NO_DOOR, TILE, WAYS,
};
use crate::world::connection::Vec3f;
use crate::world::entity::feet_step;
use crate::world::obstacles::{Span, BODY_RADIUS, P2, PLACE_STEPS, STEP_UP};
use crate::world::terrain::Terrain;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const NONE: u32 = u32::MAX;
/// A step that leaves the tile (`Flood::exits` has where it ends).
const OUT: u32 = u32::MAX - 1;
const SIDE: usize = TILE as usize;
/// How far from a door's middle a body can stand and still be in its
/// doorway: no leaf is wider than twice this.
pub(super) const DOORWAY_REACH: f32 = 8.0;

/// Whether the ground under `(x, z)` is a face: steeper than the slope rule
/// lets anybody step up onto. Never off the plate: past the mesh the ground
/// is the floor, and flat (`Terrain::gradient`).
fn is_face(terrain: &Terrain, x: f32, z: f32) -> bool {
    let limit = crate::world::terrain::SLOPE_LIMIT_DEG.to_radians().tan()
        * (1.0 + crate::world::terrain::SLOPE_SLACK);
    let (gx, gz) = terrain.gradient(x, z);
    (gx * gx + gz * gz).sqrt() > limit
}

/// What a making of the map did, for the tool to print.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    /// Tiles with a place in them.
    pub tiles: usize,
    /// Tile floods run, the floods again included.
    pub floods: usize,
    /// Rounds until no flood stepped anywhere new.
    pub rounds: usize,
    pub places: u64,
    pub links: u64,
    /// Steps asked of a creature's feet, by every flood (the floods again
    /// included).
    pub steps_asked: u64,
    pub blocks: usize,
    pub ways: usize,
    /// Pairs of blocks with a way out from the one into the other and none
    /// back (a drop): pairs, not ways, so two ways out between the same two
    /// blocks are one.
    pub one_way: usize,
    /// Blocks in a doorway.
    pub door_blocks: usize,
    /// Steps out of a tile, and off a face into the next tile, that came to
    /// no place of the tile beyond, and walks down a face that left a tile
    /// and were not gone on with in the tile beyond: none, once the rounds
    /// are done.
    pub lost_exits: usize,
    /// Lattice points of faces the flood walked down (`Flood::go_down`), in
    /// every tile: one with no place of its own can be all cliff.
    pub descended: u64,
    /// Places a body stands at in more doorways than a block names (two):
    /// the third door's leaf shut across it is not known to the map.
    pub crowded: u64,
}

/// A standing place of a tile's flood: a lattice point, the floor of it a
/// body stands on, and that floor's height exactly there.
#[derive(Debug, Clone, Copy)]
struct Spot {
    lx: u16,
    lz: u16,
    y: f32,
    floor: Floor,
    doors: [u16; 2],
}

/// A step out of the tile, and the place it ends on: its floor and height.
#[derive(Debug, Clone, Copy)]
struct Exit {
    from: u32,
    way: u8,
    y: f32,
    floor: Floor,
}

/// A place a neighbouring tile's flood stepped to: its lattice point, its
/// height and its floor.
type Entry = (i32, i32, f32, Floor);

/// A lattice point of a face that a walk down it came to, and the ground's
/// height there.
type FacePoint = (i32, i32, f32);

/// One tile's flood.
struct Flood<'a> {
    terrain: &'a Terrain,
    tile: (i16, i16),
    spots: Vec<Spot>,
    /// For each place, where each of its eight ways leads: a place of this
    /// tile, `OUT`, or `NONE`.
    to: Vec<[u32; 8]>,
    /// The first place at each lattice point of the tile, and for each place
    /// the next one at its lattice point (another floor).
    head: Vec<u32>,
    next: Vec<u32>,
    exits: Vec<Exit>,
    queue: VecDeque<u32>,
    /// The doors a body in this tile could stand in the doorway of.
    doors: Vec<u16>,
    steps: u64,
    /// The lattice points of faces in this tile that a walk down them has
    /// come to (`go_down`), a bit each, row by row.
    gone_down: Vec<u64>,
    /// How many those are.
    descended: u64,
    /// Where a walk down a face left the tile still on the face: the lattice
    /// points of faces in the tiles beyond that it goes on from.
    descents_out: Vec<FacePoint>,
    /// The places in the tiles beyond that a walk down a face came off it
    /// onto.
    landings_out: Vec<Entry>,
    /// `Stats::crowded`.
    crowded: u64,
}

/// Whether a body may be standing at the lattice point `(x, z)` on `floor`,
/// which is at `y` there: clear of everything that stands there, and not in
/// swimming depth (a land creature wades and does not swim: the step's own
/// rule, `Feet::step_to`). Over swimming depth a body stands on a top that
/// is above the floating height, and nowhere else.
///
/// Whether it is on a top is the floor's to say (`floor_at`, which counts a
/// top whose edge ends a hair from the point) and is not asked again of the
/// point alone. The feet ask at their step's own end, a hair off the point,
/// where the top holds them; asked of the point, a tread whose edge lies
/// along a line of the lattice was no top, and over deep water that row of
/// a jetty's stair was no place (the fourth read of 2026-12-29: the hair
/// `top_at` is for, left open here).
fn stands(terrain: &Terrain, x: f32, z: f32, y: f32, floor: Floor) -> bool {
    if !terrain
        .obstacles()
        .is_free_at(P2::new(x, z), BODY_RADIUS, Span::on_foot(y))
    {
        return false;
    }
    let on_a_top = matches!(floor, Floor::Top(_));
    terrain
        .float_height(x, z)
        .is_none_or(|float| on_a_top && y > float)
}

/// Why the lattice point `(x, z)` has no place on `floor`, which is at `y`
/// there, to end a line with; `None` where it has one. The bare ground there
/// is no face; a body there rests on that floor, with no top a step or less
/// over it that holds the point and would have the body's feet instead
/// (`Terrain::support`, the feet's own rule); and a body stands there
/// (`stands`).
///
/// (The second is what `floor_at` sees to for every step, and until the
/// fourth read of 2026-12-29 nothing asked it of a place: one begun on the
/// second of three tiers, inside the third, was a place to the making and to
/// every walk, and so was a block set on a tread under the next tread.)
fn no_place(terrain: &Terrain, x: f32, z: f32, y: f32, floor: Floor) -> Option<&'static str> {
    if floor == Floor::Ground && is_face(terrain, x, z) {
        return Some("is on a face");
    }
    if terrain.support(x, z, y, STEP_UP) > y + ARRIVES_WITHIN {
        return Some("is under a top that a body there would be standing on");
    }
    (!stands(terrain, x, z, y, floor)).then_some("is where no body stands")
}

/// Whether the lattice point `(x, z)` has a place on `floor`, which is at
/// `y` there (`no_place`).
fn is_place(terrain: &Terrain, x: f32, z: f32, y: f32, floor: Floor) -> bool {
    no_place(terrain, x, z, y, floor).is_none()
}

/// The place a making begins at the lattice point `(x, z)` of seed ground:
/// on the floor a body put on the ground there comes to rest on, where that
/// is a place. `None` where it begins none.
///
/// A body put down steps onto a top within a step of its feet, and from that
/// one onto the next, until nothing lifts it (`Obstacles::place`'s own
/// footing, and its allowance of tops). So a making begins on the ground, on
/// a slab a step over it, or on top of a pile of such slabs, and never part
/// of the way up one. (It asked the footing once and `floor_at` once more:
/// on three tiers it began on the second, inside the third. The fourth read
/// of 2026-12-29.)
///
/// And the body has room where it rests. The floor's own height at the point
/// can lie a little over that (it is the highest top of its band, and may be
/// one whose edge ends a hair from the point: `floor_at`), and what is a wall
/// to feet at the one height is none to feet two centimetres up: a top just
/// over a step above where the body rests. Feet that stepped to a place had
/// room where their step ended, or it was no clean step; a place begun was
/// asked only at its floor's height, and one began where the server would
/// put no body, with a way out up onto that top (the fifth read of
/// 2026-12-29).
fn begun_at(terrain: &Terrain, x: f32, z: f32) -> Option<(f32, Floor)> {
    let mut footing = terrain.ground(x, z);
    for _ in 0..PLACE_STEPS {
        let up = terrain.support(x, z, footing, STEP_UP);
        if !(up > footing) {
            break;
        }
        footing = up;
    }
    let (y, floor) = floor_at(terrain, x, z, footing)?;
    (stands(terrain, x, z, footing, floor) && is_place(terrain, x, z, y, floor))
        .then_some((y, floor))
}

impl<'a> Flood<'a> {
    fn new(terrain: &'a Terrain, tile: (i16, i16)) -> Self {
        let half = TILE as f32 * CELL * 0.5;
        let (ox, oz) = Self::origin_of(tile);
        let (x0, z0) = point(ox, oz);
        let middle = P2::new(x0 + half, z0 + half);
        let reach = half * std::f32::consts::SQRT_2 + DOORWAY_REACH;
        let doors = terrain
            .obstacles()
            .doors_near(middle, reach)
            .map(|(id, _)| id)
            .collect();
        Flood {
            terrain,
            tile,
            spots: Vec::new(),
            to: Vec::new(),
            head: vec![NONE; SIDE * SIDE],
            next: Vec::new(),
            exits: Vec::new(),
            queue: VecDeque::new(),
            doors,
            steps: 0,
            gone_down: vec![0; (SIDE * SIDE).div_ceil(64)],
            descended: 0,
            descents_out: Vec::new(),
            landings_out: Vec::new(),
            crowded: 0,
        }
    }

    /// The lattice point of a tile's first corner.
    fn origin_of(tile: (i16, i16)) -> (i32, i32) {
        (i32::from(tile.0) * TILE, i32::from(tile.1) * TILE)
    }

    /// Where the lattice point `(lx, lz)` of this tile is.
    fn xz(&self, lx: u16, lz: u16) -> (f32, f32) {
        let (ox, oz) = Self::origin_of(self.tile);
        point(ox + i32::from(lx), oz + i32::from(lz))
    }

    fn at(&self, i: u32) -> Vec3f {
        let s = &self.spots[i as usize];
        let (x, z) = self.xz(s.lx, s.lz);
        Vec3f { x, y: s.y, z }
    }

    /// The place at `(lx, lz)` on `floor`, if the flood has one.
    fn find(&self, lx: u16, lz: u16, floor: Floor) -> Option<u32> {
        let mut i = self.head[usize::from(lz) * SIDE + usize::from(lx)];
        while i != NONE {
            if self.spots[i as usize].floor == floor {
                return Some(i);
            }
            i = self.next[i as usize];
        }
        None
    }

    /// The doors whose shut leaf would touch a body standing at `(x, z)` with
    /// its feet at `y` (the first two, lowest id first), and whether there
    /// are more than those.
    fn doorways(&self, x: f32, z: f32, y: f32) -> ([u16; 2], bool) {
        let mut found = [NO_DOOR; 2];
        let mut n = 0;
        let mut more = false;
        let obstacles = self.terrain.obstacles();
        let p = P2::new(x, z);
        for &id in &self.doors {
            let Some(door) = obstacles.door(id) else {
                continue;
            };
            if (door.middle.x - x).abs() > DOORWAY_REACH
                || (door.middle.z - z).abs() > DOORWAY_REACH
            {
                continue;
            }
            if obstacles.leaf_meets(id, p, p, y, BODY_RADIUS) {
                if n < found.len() {
                    found[n] = id;
                    n += 1;
                } else {
                    more = true;
                }
            }
        }
        (found, more)
    }

    /// The place at `(lx, lz)` on `floor`, which is at `y` there: the one the
    /// flood has, or a new one, to be flooded on from. Whoever asks for a
    /// new one has seen that it is a place (`is_place`).
    fn place(&mut self, lx: u16, lz: u16, y: f32, floor: Floor) -> u32 {
        if let Some(i) = self.find(lx, lz, floor) {
            return i;
        }
        let (x, z) = self.xz(lx, lz);
        let (doors, more) = if self.doors.is_empty() {
            ([NO_DOOR; 2], false)
        } else {
            self.doorways(x, z, y)
        };
        self.crowded += u64::from(more);
        let i = self.spots.len() as u32;
        let at = usize::from(lz) * SIDE + usize::from(lx);
        self.spots.push(Spot {
            lx,
            lz,
            y,
            floor,
            doors,
        });
        self.to.push([NONE; 8]);
        self.next.push(self.head[at]);
        self.head[at] = i;
        self.queue.push_back(i);
        i
    }

    /// Flood on from every place not yet flooded from.
    fn drain(&mut self) {
        let (ox, oz) = Self::origin_of(self.tile);
        while let Some(i) = self.queue.pop_front() {
            let here = self.at(i);
            let (lx, lz) = {
                let s = &self.spots[i as usize];
                (i32::from(s.lx), i32::from(s.lz))
            };
            for (w, (dx, dz)) in WAYS.iter().enumerate() {
                let (nx, nz) = (lx + dx, lz + dz);
                let (x, z) = point(ox + nx, oz + nz);
                if !self.terrain.on_plate(x, z) {
                    continue;
                }
                self.steps += 1;
                let Some(there) = feet_step(self.terrain, here, Vec3f { x, y: here.y, z }) else {
                    continue;
                };
                // What it came to: the point's own floor there.
                let Some((y, floor)) = floor_at(self.terrain, x, z, there.y) else {
                    continue;
                };
                if floor == Floor::Ground && is_face(self.terrain, x, z) {
                    // Onto a face: no place, and the way on is down it.
                    self.go_down(nx, nz, y);
                    continue;
                }
                let inside = (0..TILE).contains(&nx) && (0..TILE).contains(&nz);
                let known = if inside {
                    self.find(nx as u16, nz as u16, floor)
                } else {
                    None
                };
                if known.is_none() && !is_place(self.terrain, x, z, y, floor) {
                    continue;
                }
                self.to[i as usize][w] = if inside {
                    known.unwrap_or_else(|| self.place(nx as u16, nz as u16, y, floor))
                } else {
                    self.exits.push(Exit {
                        from: i,
                        way: w as u8,
                        y,
                        floor,
                    });
                    OUT
                };
            }
        }
    }

    /// Walk on down a face from the lattice point `(lx, lz)` of it (counted
    /// in this tile's lattice, where it may lie a step outside the tile),
    /// the ground there being at `y`: from lattice point to lattice point
    /// over the face by steps of the feet that do not rise, each point once.
    /// Wherever a step comes off the face onto a floor that is a place, that
    /// place is flooded on from: one of this tile's, or one for the tile
    /// beyond to begin from (`landings_out`). A walk that leaves the tile
    /// still on the face goes on in the tile beyond (`descents_out`).
    fn go_down(&mut self, lx: i32, lz: i32, y: f32) {
        let (ox, oz) = Self::origin_of(self.tile);
        let in_tile = |lx: i32, lz: i32| (0..TILE).contains(&lx) && (0..TILE).contains(&lz);
        let mut stack = vec![(lx, lz, y)];
        while let Some((lx, lz, y)) = stack.pop() {
            if !in_tile(lx, lz) {
                self.descents_out.push((ox + lx, oz + lz, y));
                continue;
            }
            let bit = lz as usize * SIDE + lx as usize;
            let (word, mask) = (bit / 64, 1u64 << (bit % 64));
            if self.gone_down[word] & mask != 0 {
                continue;
            }
            self.gone_down[word] |= mask;
            self.descended += 1;
            let (x, z) = point(ox + lx, oz + lz);
            let here = Vec3f { x, y, z };
            for (dx, dz) in WAYS {
                let (nx, nz) = (lx + dx, lz + dz);
                let (x, z) = point(ox + nx, oz + nz);
                if !self.terrain.on_plate(x, z) {
                    continue;
                }
                self.steps += 1;
                let Some(there) = feet_step(self.terrain, here, Vec3f { x, y: here.y, z }) else {
                    continue;
                };
                let Some((y, floor)) = floor_at(self.terrain, x, z, there.y) else {
                    continue;
                };
                if floor == Floor::Ground && is_face(self.terrain, x, z) {
                    // On down the face, and never up it: over the crest
                    // between two faces a step ends higher than it began.
                    if y <= here.y {
                        stack.push((nx, nz, y));
                    }
                    continue;
                }
                // Off the face.
                if !in_tile(nx, nz) {
                    if is_place(self.terrain, x, z, y, floor) {
                        self.landings_out.push((ox + nx, oz + nz, y, floor));
                    }
                } else if self.find(nx as u16, nz as u16, floor).is_none()
                    && is_place(self.terrain, x, z, y, floor)
                {
                    self.place(nx as u16, nz as u16, y, floor);
                }
            }
        }
    }

    /// Flood from the places neighbouring tiles stepped to, on down the
    /// faces their walks came into this tile on, and then from every lattice
    /// point of `seed` ground that is a place.
    fn run(
        &mut self,
        entries: &[Entry],
        descents: &[FacePoint],
        seed: &(dyn Fn(f32, f32) -> bool + Sync),
    ) {
        let (ox, oz) = Self::origin_of(self.tile);
        for &(ix, iz, y, floor) in entries {
            self.place((ix - ox) as u16, (iz - oz) as u16, y, floor);
        }
        self.drain();
        for &(ix, iz, y) in descents {
            self.go_down(ix - ox, iz - oz, y);
            self.drain();
        }
        for lz in 0..TILE as u16 {
            for lx in 0..TILE as u16 {
                // Where the flood has a place on the ground already, that is
                // the place a making begins there (the ground is the footing
                // wherever it is a floor of the point, `floor_at`): nothing
                // more to ask.
                if self.find(lx, lz, Floor::Ground).is_some() {
                    continue;
                }
                let (x, z) = self.xz(lx, lz);
                if !(self.terrain.on_plate(x, z) && seed(x, z)) {
                    continue;
                }
                let Some((y, floor)) = begun_at(self.terrain, x, z) else {
                    continue;
                };
                if self.find(lx, lz, floor).is_some() {
                    continue;
                }
                self.place(lx, lz, y, floor);
                self.drain();
            }
        }
    }

    /// The place `a`'s way `w` leads to, when that place is in this tile and
    /// steps back.
    fn both(&self, a: u32, w: usize) -> Option<u32> {
        let j = self.to[a as usize][w];
        (j < OUT && self.to[j as usize][BACK[w]] == a).then_some(j)
    }

    /// Whether two places may lie in one block: both on the bare ground or
    /// both on one floor, and in the same doorways.
    fn alike(&self, a: u32, b: u32) -> bool {
        let (a, b) = (&self.spots[a as usize], &self.spots[b as usize]);
        a.floor == b.floor && a.doors == b.doors
    }

    /// Cut the places into blocks: for each place, its block; and the blocks.
    fn cut(&self) -> (Vec<u32>, Vec<Block>) {
        let mut order: Vec<u32> = (0..self.spots.len() as u32).collect();
        order.sort_unstable_by_key(|&i| {
            let s = &self.spots[i as usize];
            (s.lz, s.lx, s.floor)
        });
        let mut of = vec![NONE; self.spots.len()];
        let mut blocks = Vec::new();
        let mut row: Vec<u32> = Vec::new();
        let mut next_row: Vec<u32> = Vec::new();
        for first in order {
            if of[first as usize] != NONE {
                continue;
            }
            let free = |of: &[u32], p: u32| of[p as usize] == NONE && self.alike(first, p);
            // Along +x, then row after row along +z while the whole row is
            // free and linked to the row before it and along itself.
            row.clear();
            row.push(first);
            while let Some(next) = self.both(row[row.len() - 1], 0).filter(|&p| free(&of, p)) {
                row.push(next);
            }
            let id = blocks.len() as u32;
            let mut depth = 0u16;
            loop {
                for &p in &row {
                    of[p as usize] = id;
                }
                depth += 1;
                next_row.clear();
                for (c, &p) in row.iter().enumerate() {
                    let Some(below) = self.both(p, 2).filter(|&q| free(&of, q)) else {
                        break;
                    };
                    if c > 0 && self.both(next_row[c - 1], 0) != Some(below) {
                        break;
                    }
                    next_row.push(below);
                }
                if next_row.len() != row.len() {
                    break;
                }
                std::mem::swap(&mut row, &mut next_row);
            }
            let s = &self.spots[first as usize];
            blocks.push(Block {
                tile: self.tile,
                x0: s.lx,
                z0: s.lz,
                x1: s.lx + row.len() as u16 - 1,
                z1: s.lz + depth - 1,
                ground: s.floor == Floor::Ground,
                band: match s.floor {
                    Floor::Ground => 0,
                    Floor::Top(of) => of,
                },
                doors: s.doors,
            });
        }
        (of, blocks)
    }
}

/// A step from a block of one tile into a place of another: the block it is
/// from, the place of that block it is taken from, and the lattice point and
/// floor it ends on.
#[derive(Debug, Clone, Copy)]
struct Crossing {
    from: u32,
    way: u8,
    at: (u16, u16),
    to: (i32, i32, Floor),
    y: f32,
}

/// What is kept of a tile once it is flooded and cut.
struct Cut {
    tile: (i16, i16),
    blocks: Vec<Block>,
    /// The ways out of each block into blocks of the same tile, `Way::to`
    /// counted within the tile.
    ways: Vec<Vec<Way>>,
    crossings: Vec<Crossing>,
    /// The block of each place on the tile's outermost rows, by where it is
    /// in the tile and its floor.
    rim: HashMap<(u16, u16, Floor), u32>,
    /// The lattice points of faces on the tile's outermost rows that its
    /// flood walked down.
    rim_faces: HashSet<(u16, u16)>,
    /// Where its walks down faces left the tile (`Flood::descents_out`) and
    /// the places beyond that they came off a face onto
    /// (`Flood::landings_out`), each once, in order.
    descents_out: Vec<FacePoint>,
    landings_out: Vec<Entry>,
    places: u64,
    links: u64,
    steps: u64,
    descended: u64,
    crowded: u64,
}

/// How many of the tiles' steps out came to nothing in the tiles `in_window`
/// says are the making's: a step across a tile's border to a place, a place
/// come off a face onto, or a walk down a face that left its tile, which the
/// tile beyond does not have. None in a making that works, since the rounds
/// hand every one of them on until the tile beyond has it (`make`); the tool
/// writes no map that lost one. Every tile flooded is asked, one with no
/// place of its own too: a tile that is all cliff is walked down, and what
/// its walk handed on is looked for like any other's.
///
/// (It was counted in the middle of the making, where no test could give it
/// anything to count: every test asked only that it was none, and with the
/// counting taken out every test passed. The fifth read of 2026-12-29.)
fn lost_exits(cuts: &BTreeMap<(i16, i16), Cut>, in_window: &dyn Fn((i16, i16)) -> bool) -> usize {
    let lost_place = |ix: i32, iz: i32, floor: Floor| {
        let (tile, (lx, lz)) = tile_of(ix, iz);
        let has = cuts
            .get(&(tile.1, tile.0))
            .is_some_and(|there| there.rim.contains_key(&(lx, lz, floor)));
        usize::from(!has && in_window(tile))
    };
    let mut lost = 0;
    for cut in cuts.values() {
        for c in &cut.crossings {
            lost += lost_place(c.to.0, c.to.1, c.to.2);
        }
        for &(ix, iz, _, floor) in &cut.landings_out {
            // A place come off a face onto is begun from by its own tile.
            lost += lost_place(ix, iz, floor);
        }
        for &(ix, iz, _) in &cut.descents_out {
            let (tile, at) = tile_of(ix, iz);
            let has = cuts
                .get(&(tile.1, tile.0))
                .is_some_and(|there| there.rim_faces.contains(&at));
            lost += usize::from(!has && in_window(tile));
        }
    }
    lost
}

/// What the floods of `cuts` did, added up into `stats`: the places, the
/// links and the face points of every tile flooded, and what the making
/// lost (`lost_exits`). One with no place of its own may still have been
/// walked down (a tile that is all cliff), and what its walk handed on is
/// looked for like any other's. (Such a tile was dropped before anything of
/// it was counted or looked for; the fourth read of 2026-12-29.)
///
/// Apart from `make`, so that a test can hand it floods that did lose
/// something: a whole making never does, and with the count of what was
/// lost set to nought every test passed (a planted fault, 2026-12-29).
fn tally(
    stats: &mut Stats,
    cuts: &BTreeMap<(i16, i16), Cut>,
    in_window: &dyn Fn((i16, i16)) -> bool,
) {
    stats.lost_exits = lost_exits(cuts, in_window);
    for cut in cuts.values() {
        stats.places += cut.places;
        stats.links += cut.links;
        stats.descended += cut.descended;
        stats.crowded += cut.crowded;
    }
}

/// A step from a place of one block into a place of another: the two
/// blocks, which of the eight ways it is, and the place it is taken from.
type Step = (u32, u32, u8, (u16, u16));

/// The ways out that a list of steps between blocks comes to. Straight steps
/// side by side from one block into another are one way out. Of the corner
/// steps, the first is kept between two blocks that no straight way joins.
fn ways_of(mut steps: Vec<Step>) -> Vec<(u32, Way)> {
    // Along the border: the coordinate that stays, then the one that runs.
    let key = |&(from, to, way, (lx, lz)): &Step| {
        let (stays, runs) = if way < 2 { (lx, lz) } else { (lz, lx) };
        (from, to, way, stays, runs)
    };
    steps.sort_unstable_by_key(key);
    steps.dedup();
    let mut out = Vec::new();
    let mut joined: HashSet<(u32, u32)> = HashSet::new();
    let mut k = 0;
    while k < steps.len() {
        let (from, to, way, at) = steps[k];
        if way >= 4 {
            k += 1;
            continue;
        }
        let mut end = k + 1;
        while end < steps.len() {
            let (a, b) = (key(&steps[end - 1]), key(&steps[end]));
            if (a.0, a.1, a.2, a.3) != (b.0, b.1, b.2, b.3) || b.4 != a.4 + 1 {
                break;
            }
            end += 1;
        }
        out.push((
            from,
            Way {
                to,
                way,
                from: at,
                len: (end - k) as u16,
            },
        ));
        joined.insert((from, to));
        k = end;
    }
    for &(from, to, way, at) in &steps {
        if way >= 4 && joined.insert((from, to)) {
            out.push((
                from,
                Way {
                    to,
                    way,
                    from: at,
                    len: 1,
                },
            ));
        }
    }
    out
}

/// Flood one tile and cut it.
fn flood_tile(
    terrain: &Terrain,
    tile: (i16, i16),
    entries: &[Entry],
    descents: &[FacePoint],
    seed: &(dyn Fn(f32, f32) -> bool + Sync),
) -> Cut {
    let mut flood = Flood::new(terrain, tile);
    flood.run(entries, descents, seed);
    let (of, blocks) = flood.cut();
    let (ox, oz) = Flood::origin_of(tile);
    let mut steps: Vec<Step> = Vec::new();
    let mut links = 0u64;
    for (i, to) in flood.to.iter().enumerate() {
        let s = &flood.spots[i];
        for (w, &j) in to.iter().enumerate() {
            if j == NONE {
                continue;
            }
            links += 1;
            if j == OUT || of[i] == of[j as usize] {
                continue;
            }
            steps.push((of[i], of[j as usize], w as u8, (s.lx, s.lz)));
        }
    }
    let mut ways = vec![Vec::new(); blocks.len()];
    for (from, way) in ways_of(steps) {
        ways[from as usize].push(way);
    }
    let crossings = flood
        .exits
        .iter()
        .map(|e| {
            let s = &flood.spots[e.from as usize];
            let (dx, dz) = WAYS[usize::from(e.way)];
            Crossing {
                from: of[e.from as usize],
                way: e.way,
                at: (s.lx, s.lz),
                to: (
                    ox + i32::from(s.lx) + dx,
                    oz + i32::from(s.lz) + dz,
                    e.floor,
                ),
                y: e.y,
            }
        })
        .collect();
    let last = TILE as u16 - 1;
    let rim = flood
        .spots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.lx == 0 || s.lz == 0 || s.lx == last || s.lz == last)
        .map(|(i, s)| ((s.lx, s.lz, s.floor), of[i]))
        .collect();
    let gone_down = |lx: u16, lz: u16| {
        let bit = usize::from(lz) * SIDE + usize::from(lx);
        flood.gone_down[bit / 64] & (1u64 << (bit % 64)) != 0
    };
    let rim_faces = (0..=last)
        .flat_map(|k| [(k, 0), (k, last), (0, k), (last, k)])
        .filter(|&(lx, lz)| gone_down(lx, lz))
        .collect();
    let mut descents_out = flood.descents_out;
    descents_out.sort_unstable_by_key(|d| (d.0, d.1));
    descents_out.dedup_by_key(|d| (d.0, d.1));
    let mut landings_out = flood.landings_out;
    landings_out.sort_unstable_by_key(|e| (e.0, e.1, e.3));
    landings_out.dedup_by_key(|e| (e.0, e.1, e.3));
    Cut {
        tile,
        blocks,
        ways,
        crossings,
        rim,
        rim_faces,
        descents_out,
        landings_out,
        places: flood.spots.len() as u64,
        links,
        steps: flood.steps,
        descended: flood.descended,
        crowded: flood.crowded,
    }
}

/// A spot, for a tool outside the crate to ask the map about (the point type
/// is the world's own and not named out there).
pub fn spot(x: f32, y: f32, z: f32) -> Vec3f {
    Vec3f { x, y, z }
}

/// A spot's three numbers, for the same.
pub fn xyz(p: Vec3f) -> (f32, f32, f32) {
    (p.x, p.y, p.z)
}

/// What a creature's feet do at the lattice point nearest `(x, z)`, on every
/// floor of it (the ground and each top that holds the point): whether a
/// body stands there, and each of the eight steps from it with the place it
/// comes to and the step back, as lines to read. For the tool, when a map
/// comes out other than expected.
pub fn probe(terrain: &Terrain, x: f32, z: f32) -> Vec<String> {
    let off_the_plate = || vec![format!("({x}, {z}) is off the plate: nothing stands there")];
    let Some((ix, iz)) = super::lattice_of(terrain, Vec3f { x, y: 0.0, z }) else {
        return off_the_plate();
    };
    // The lattice point nearest a spot at the plate's very edge may lie past
    // it: no making asks anything there.
    let (x, z) = point(ix, iz);
    if !terrain.on_plate(x, z) {
        return off_the_plate();
    }
    let ground = terrain.ground(x, z);
    let (gx, gz) = terrain.gradient(x, z);
    let mut lines = vec![format!(
        "lattice ({ix}, {iz}) at ({x:.3}, {z:.3}): ground {ground:.4}, gradient ({gx:.3}, {gz:.3}) = {:.1} degrees",
        (gx * gx + gz * gz).sqrt().atan().to_degrees(),
    )];
    // Every floor of the point, the highest first.
    let mut floors = Vec::new();
    let mut most = ground + 200.0;
    while let Some(top) = super::top_at(terrain, x, z, most) {
        if top <= ground || floors.len() >= 32 {
            break;
        }
        floors.push(top);
        most = top.next_down();
    }
    floors.push(ground);
    // Whether the floor a step came to rest on at a lattice point is a place.
    let told = |x: f32, z: f32, y: f32| match floor_at(terrain, x, z, y) {
        None => "no floor of the point".to_string(),
        Some((at, floor)) => match no_place(terrain, x, z, at, floor) {
            None => format!("{at:.4} {floor:?}, a place"),
            Some(why) => format!("{at:.4} {floor:?}, no place: it {why}"),
        },
    };
    for y in floors {
        let here = Vec3f { x, y, z };
        lines.push(format!(
            " floor {y:.4} (band {}): {}",
            band(y),
            told(x, z, y)
        ));
        for (w, (dx, dz)) in WAYS.iter().enumerate() {
            let (nx, nz) = point(ix + dx, iz + dz);
            if !terrain.on_plate(nx, nz) {
                lines.push(format!("   way {w} ({dx:>2}, {dz:>2}): off the plate"));
                continue;
            }
            let there = feet_step(terrain, here, Vec3f { x: nx, y, z: nz });
            let back = there.and_then(|t| feet_step(terrain, t, Vec3f { x, y: t.y, z }));
            lines.push(format!(
                "   way {w} ({dx:>2}, {dz:>2}): there {}, back {}",
                there.map_or("no".to_string(), |t| format!(
                    "{:.4}: {}",
                    t.y,
                    told(nx, nz, t.y)
                )),
                back.map_or("no".to_string(), |b| format!("{:.4}", b.y)),
            ));
        }
    }
    lines
}

/// `terrain` with every door standing open: what the map is flooded on.
/// Anyone may open any door, and a block in a doorway says which door it is
/// (`Block::doors`).
pub fn doors_open(terrain: &Terrain) -> Terrain {
    let open = (*terrain.obstacles_handle()).clone();
    for id in 0..open.door_count() as u16 {
        open.set_open(id, true);
    }
    terrain.clone().with_obstacles(Arc::new(open))
}

/// The first and the last tile, each way, that touch `window`'s part of the
/// plate (all of it without one; none, the first past the last, for a window
/// that does not meet the plate). A window is kept to the plate first: no
/// place lies off it, and a corner far enough out has no tile of its own
/// (its number came round to another's, and a box that wide asked for
/// thousands of millions of tiles; the second read of 2026-12-29).
fn tiles_touching(terrain: &Terrain, window: Option<(P2, P2)>) -> ((i16, i16), (i16, i16)) {
    let (min_x, min_z) = terrain.min_corner();
    let extent = terrain.grid_size() as f32 * terrain.cell_size();
    let (max_x, max_z) = (min_x + extent, min_z + extent);
    let (lo, hi) = window.unwrap_or((P2::new(min_x, min_z), P2::new(max_x, max_z)));
    // A window that does not meet the plate touches no tile (kept to the
    // plate corner by corner, it came out the tile at the nearest edge). A
    // number that is none meets nothing.
    let meets = lo.x <= max_x && hi.x >= min_x && lo.z <= max_z && hi.z >= min_z;
    if !meets {
        return ((1, 1), (0, 0));
    }
    let tile_at = |p: P2| {
        // `max` then `min`, so a number that is none comes out a corner of
        // the plate as well.
        let (ix, iz) = super::on(p.x.max(min_x).min(max_x), p.z.max(min_z).min(max_z));
        tile_of(ix, iz).0
    };
    (tile_at(lo), tile_at(hi))
}

/// Every tile that touches the plate, in tile order: the tiles a map of all
/// of `terrain` can have a block in.
pub fn plate_tiles(terrain: &Terrain) -> Vec<(i16, i16)> {
    let (lo, hi) = tiles_touching(terrain, None);
    (lo.1..=hi.1)
        .flat_map(|tz| (lo.0..=hi.0).map(move |tx| (tx, tz)))
        .collect()
}

/// The route map of `terrain`, with every door open: flooded from every
/// lattice point of the ground `seed` says an animal may be put on that is a
/// place, by the steps of a creature's feet and down the faces they come
/// onto. `window` keeps it to the tiles that touch a box of the ground (the
/// whole plate without one); `threads` floods that many tiles at once;
/// `progress` is told as each round ends.
pub fn make(
    terrain: &Terrain,
    seed: &(dyn Fn(f32, f32) -> bool + Sync),
    window: Option<(P2, P2)>,
    threads: usize,
    progress: &(dyn Fn(&str) + Sync),
) -> (Routes, Stats) {
    let terrain = doors_open(terrain);
    let terrain = &terrain;

    // The tiles that touch the window (or the plate).
    let (lo_tile, hi_tile) = tiles_touching(terrain, window);
    let in_window = |tile: (i16, i16)| {
        (lo_tile.0..=hi_tile.0).contains(&tile.0) && (lo_tile.1..=hi_tile.1).contains(&tile.1)
    };
    let mut todo: BTreeSet<(i16, i16)> = BTreeSet::new();
    for tz in lo_tile.1..=hi_tile.1 {
        for tx in lo_tile.0..=hi_tile.0 {
            todo.insert((tz, tx));
        }
    }

    // Round after round: flood the tiles that have somewhere new to begin
    // from, and hand each one's steps out to its neighbours.
    let mut cuts: BTreeMap<(i16, i16), Cut> = BTreeMap::new();
    let mut entries: BTreeMap<(i16, i16), Vec<Entry>> = BTreeMap::new();
    let mut descents: BTreeMap<(i16, i16), Vec<FacePoint>> = BTreeMap::new();
    let mut stats = Stats::default();
    while !todo.is_empty() {
        stats.rounds += 1;
        let work: Vec<(i16, i16)> = todo.iter().map(|&(tz, tx)| (tx, tz)).collect();
        let next = AtomicUsize::new(0);
        let done: Mutex<Vec<Cut>> = Mutex::new(Vec::new());
        let (entries_ref, descents_ref) = (&entries, &descents);
        std::thread::scope(|scope| {
            for _ in 0..threads.max(1) {
                scope.spawn(|| loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&tile) = work.get(k) else {
                        break;
                    };
                    let key = (tile.1, tile.0);
                    let begin = entries_ref.get(&key).map_or(&[][..], Vec::as_slice);
                    let down = descents_ref.get(&key).map_or(&[][..], Vec::as_slice);
                    let cut = flood_tile(terrain, tile, begin, down, seed);
                    done.lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(cut);
                });
            }
        });
        let flooded = done
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        stats.floods += flooded.len();
        for cut in flooded {
            stats.steps_asked += cut.steps;
            cuts.insert((cut.tile.1, cut.tile.0), cut);
        }
        // Where this round's floods stepped out to a place the tile beyond
        // does not have, or walked on down a face it has not gone down, that
        // tile begins from there too, next round.
        let mut again: BTreeSet<(i16, i16)> = BTreeSet::new();
        for &(tz, tx) in &todo {
            let Some(cut) = cuts.get(&(tz, tx)) else {
                continue;
            };
            let stepped_to = cut
                .crossings
                .iter()
                .map(|c| (c.to.0, c.to.1, c.y, c.to.2))
                .chain(cut.landings_out.iter().copied());
            for (ix, iz, y, floor) in stepped_to {
                let (tile, (lx, lz)) = tile_of(ix, iz);
                if !in_window(tile) {
                    continue;
                }
                let key = (tile.1, tile.0);
                let has = cuts
                    .get(&key)
                    .is_some_and(|there| there.rim.contains_key(&(lx, lz, floor)));
                if has {
                    continue;
                }
                let begin = entries.entry(key).or_default();
                if !begin.iter().any(|e| (e.0, e.1, e.3) == (ix, iz, floor)) {
                    begin.push((ix, iz, y, floor));
                    again.insert(key);
                }
            }
            for &(ix, iz, y) in &cut.descents_out {
                let (tile, (lx, lz)) = tile_of(ix, iz);
                if !in_window(tile) {
                    continue;
                }
                let key = (tile.1, tile.0);
                let has = cuts
                    .get(&key)
                    .is_some_and(|there| there.rim_faces.contains(&(lx, lz)));
                if has {
                    continue;
                }
                let down = descents.entry(key).or_default();
                if !down.iter().any(|d| (d.0, d.1) == (ix, iz)) {
                    down.push((ix, iz, y));
                    again.insert(key);
                }
            }
        }
        for begin in entries.values_mut() {
            begin.sort_unstable_by_key(|e| (e.0, e.1, e.3));
        }
        for down in descents.values_mut() {
            down.sort_unstable_by_key(|d| (d.0, d.1));
        }
        progress(&format!(
            "round {}: {} tiles flooded, {} to flood again",
            stats.rounds,
            todo.len(),
            again.len()
        ));
        todo = again;
    }

    // What the floods did, of every tile flooded, before the tiles with no
    // place are dropped (`tally`).
    tally(&mut stats, &cuts, &in_window);

    // Put the tiles together: the blocks in tile order, and the steps from
    // tile to tile as ways out.
    cuts.retain(|_, cut| !cut.blocks.is_empty());
    let mut base: HashMap<(i16, i16), u32> = HashMap::new();
    let mut blocks: Vec<Block> = Vec::new();
    for cut in cuts.values() {
        base.insert(cut.tile, blocks.len() as u32);
        blocks.extend(cut.blocks.iter().copied());
    }
    // The block of a place on the rim of the tile it lies in.
    let on_the_rim = |ix: i32, iz: i32, floor: Floor| {
        let (tile, (lx, lz)) = tile_of(ix, iz);
        cuts.get(&(tile.1, tile.0))
            .and_then(|there| there.rim.get(&(lx, lz, floor)).map(|b| b + base[&tile]))
    };
    let mut ways: Vec<Vec<Way>> = Vec::with_capacity(blocks.len());
    let mut steps: Vec<Step> = Vec::new();
    for cut in cuts.values() {
        let first = base[&cut.tile];
        for of_block in &cut.ways {
            ways.push(
                of_block
                    .iter()
                    .map(|w| Way {
                        to: w.to + first,
                        ..*w
                    })
                    .collect(),
            );
        }
        for c in &cut.crossings {
            // (One that leads to no place of the tile beyond is counted
            // among what was lost, where that tile is the making's.)
            let Some(to) = on_the_rim(c.to.0, c.to.1, c.to.2) else {
                continue;
            };
            steps.push((c.from + first, to, c.way, c.at));
        }
        // (No way leads down a face to a place come off it onto.)
    }
    for (from, way) in ways_of(steps) {
        ways[from as usize].push(way);
    }
    stats.tiles = cuts.len();
    stats.blocks = blocks.len();
    stats.ways = ways.iter().map(Vec::len).sum();
    stats.door_blocks = blocks.iter().filter(|b| b.doors[0] != NO_DOOR).count();
    let pairs: HashSet<(u32, u32)> = ways
        .iter()
        .enumerate()
        .flat_map(|(from, of_block)| of_block.iter().map(move |w| (from as u32, w.to)))
        .collect();
    stats.one_way = pairs
        .iter()
        .filter(|(from, to)| !pairs.contains(&(*to, *from)))
        .count();
    (Routes::from_parts(blocks, ways), stats)
}

/// What a walk over the blocks `blocks` of `routes` finds wrong, on `terrain`
/// as the map was made on it (every door open): the steps it asked of a
/// creature's feet, and the first `most` faults, a line each. Two things are
/// walked. Inside each block, every place steps to the next place along x and
/// along z and back, and the step ends in the block (`Routes::stepped_to`).
/// And every step of every way out is taken from the block's own place,
/// clean, and ends in the block the way names. A map with no fault is one a
/// creature can aim by.
pub fn faults(
    routes: &Routes,
    terrain: &Terrain,
    blocks: std::ops::Range<usize>,
    most: usize,
) -> (u64, Vec<String>) {
    let mut asked = 0u64;
    let mut found: Vec<String> = Vec::new();
    for i in blocks {
        let Some(b) = routes.block(i as u32) else {
            break;
        };
        for lz in b.z0..=b.z1 {
            for lx in b.x0..=b.x1 {
                let here = routes.place_at(terrain, b, lx, lz);
                for (nx, nz) in [(lx + 1, lz), (lx, lz + 1)] {
                    if !b.holds(nx, nz) {
                        continue;
                    }
                    let there = routes.place_at(terrain, b, nx, nz);
                    asked += 2;
                    let forth = feet_step(terrain, here, Vec3f { y: here.y, ..there });
                    let back = feet_step(terrain, there, Vec3f { y: there.y, ..here });
                    let own = Some(i as u32);
                    let walked = forth.is_some_and(|p| routes.stepped_to(terrain, p) == own)
                        && back.is_some_and(|p| routes.stepped_to(terrain, p) == own);
                    if !walked && found.len() < most {
                        found.push(format!(
                            "block {i} {b:?}: its places ({lx}, {lz}) and ({nx}, {nz}) do not step to each other"
                        ));
                    }
                }
            }
        }
        for way in routes.ways_out(i as u32) {
            for k in 0..way.len {
                let (lx, lz) = way.place(k);
                let from = routes.place_at(terrain, b, lx, lz);
                let (ix, iz) = b.lattice(lx, lz);
                let (dx, dz) = WAYS[usize::from(way.way & 7)];
                let (x, z) = point(ix + dx, iz + dz);
                asked += 1;
                let there = feet_step(terrain, from, Vec3f { x, y: from.y, z });
                let led = there.is_some_and(|p| routes.stepped_to(terrain, p) == Some(way.to));
                if !led && found.len() < most {
                    found.push(format!(
                        "block {i} {b:?}: step {k} of {way:?} {}",
                        if there.is_some() {
                            "ends in another block"
                        } else {
                            "is not taken"
                        }
                    ));
                }
            }
        }
    }
    (asked, found)
}

/// What a walk over the blocks `blocks` of `routes` finds missing from it, on
/// `terrain` as the map was made on it (every door open): the steps it asked
/// of a creature's feet; the first `most` things missing, a line each; and
/// the lattice points of faces that the blocks' places step onto, each with
/// its block (once each, in order). `faults` asks whether what the map holds
/// is so; this asks whether it holds all the feet step to from it. From every
/// place of a block, each of the eight steps that the feet take clean onto a
/// floor of the next lattice point is looked up, but for the straight steps
/// to the block's own places, which `faults` asks. A step that ends in the
/// block itself is one of its own (a corner step inside it). Where the map
/// has a place of another block there, the block must have a way out that
/// carries the step: for a straight step, a way of that kind into that block
/// with a step from that place; for a corner step, any way into that block
/// (of the corner steps between two blocks one is kept, and none where a
/// straight way joins them). Where the map has no place there, there is none
/// (`no_place`).
///
/// A step that ends on a face comes to no place, and the way on is down the
/// face: `unreached` goes down it from the points given back here, as the
/// flood does.
///
/// (Nothing asked this of a made map before the review of 2026-12-29: a map
/// with a way out dropped was walked without a fault and written. Until the
/// second read of that day only the places on a block's border were asked,
/// and of those only the steps that left its rectangle. Until the third read
/// nothing looked down a face.)
pub fn missing(
    routes: &Routes,
    terrain: &Terrain,
    blocks: std::ops::Range<usize>,
    most: usize,
) -> (u64, Vec<String>, Vec<(u32, i32, i32)>) {
    let mut asked = 0u64;
    let mut found: Vec<String> = Vec::new();
    let mut entered: Vec<(u32, i32, i32)> = Vec::new();
    for i in blocks {
        let Some(b) = routes.block(i as u32) else {
            break;
        };
        let ways = routes.ways_out(i as u32);
        for lz in b.z0..=b.z1 {
            for lx in b.x0..=b.x1 {
                let here = routes.place_at(terrain, b, lx, lz);
                let (ix, iz) = b.lattice(lx, lz);
                for (w, (dx, dz)) in WAYS.iter().enumerate() {
                    let (nx, nz) = (i32::from(lx) + dx, i32::from(lz) + dz);
                    let inside = (i32::from(b.x0)..=i32::from(b.x1)).contains(&nx)
                        && (i32::from(b.z0)..=i32::from(b.z1)).contains(&nz);
                    let (x, z) = point(ix + dx, iz + dz);
                    // A straight step to a place of the block is `faults`'.
                    if (inside && w < 4) || !terrain.on_plate(x, z) {
                        continue;
                    }
                    asked += 1;
                    let Some(there) = feet_step(terrain, here, Vec3f { x, y: here.y, z }) else {
                        continue;
                    };
                    let Some((y, floor)) = floor_at(terrain, x, z, there.y) else {
                        continue;
                    };
                    if floor == Floor::Ground && is_face(terrain, x, z) {
                        entered.push((i as u32, ix + dx, iz + dz));
                        continue;
                    }
                    let lacks = match routes.at_floor(ix + dx, iz + dz, floor) {
                        Some(to) if to == i as u32 => None,
                        Some(to) => {
                            let carried = ways.iter().any(|way| {
                                way.to == to
                                    && (w >= 4 || (usize::from(way.way) == w && way.takes(lx, lz)))
                            });
                            (!carried).then(|| format!("is no way out into block {to}"))
                        }
                        None => is_place(terrain, x, z, y, floor).then(|| {
                            format!("comes to a place the map lacks, ({x:.2}, {y:.2}, {z:.2})")
                        }),
                    };
                    if let Some(lacks) = lacks {
                        if found.len() < most {
                            found.push(format!(
                                "block {i} {b:?}: the step by way {w} from ({lx}, {lz}) {lacks}"
                            ));
                        }
                    }
                }
            }
        }
    }
    entered.sort_unstable();
    entered.dedup();
    (asked, found, entered)
}

/// What a walk over the blocks `blocks` of `routes` finds wrong with their
/// places themselves, on `terrain` as the map was made on it (every door
/// open): the places it asked, and the first `most` faults, a line each. Of
/// every place of every block it asks what the making asked before it kept
/// one: that its floor is there (for a block on a floor, a top of its band
/// that holds the point; for a block on the ground, the bare ground, with no
/// top lying on it there and no kerb a step or less over it that a body there
/// would be standing on, `floor_at`), that it is a place (`no_place`: no
/// face, no top a step or less over it that would have a body's feet
/// instead, a body stands), and that the doors whose shut leaf would touch a
/// body there are the doors its block names (the first two, lowest first).
///
/// (`faults` and `missing` ask steps, so a block of one place with no way
/// out was asked nothing, wherever it lay; and no walk read the doors a
/// block names, which are all the map knows of doors. The second read of
/// 2026-12-29. The doors are asked of the grid of what stands near the
/// place, `Obstacles::doorways_at`, and not of the doors near a tile, as the
/// making asks: a leaf wider than the making looks for is found here. And
/// until the third read a place on the ground under a slab a step high, in
/// the middle of a dais, was a place to this walk: the bare ground is there
/// and a body has room, standing in the slab. A floor is asked for by what
/// it is, too, and not by the height it was given back at, which is not
/// always given back the same, `Routes::at_floor`.)
pub fn places(
    routes: &Routes,
    terrain: &Terrain,
    blocks: std::ops::Range<usize>,
    most: usize,
) -> (u64, Vec<String>) {
    let mut asked = 0u64;
    let mut found: Vec<String> = Vec::new();
    let obstacles = terrain.obstacles();
    for i in blocks {
        let Some(b) = routes.block(i as u32) else {
            break;
        };
        for lz in b.z0..=b.z1 {
            for lx in b.x0..=b.x1 {
                asked += 1;
                let (ix, iz) = b.lattice(lx, lz);
                let (x, z) = point(ix, iz);
                let y = routes.height_at(terrain, b, lx, lz);
                let mut named = [NO_DOOR; 2];
                let doors = obstacles.doorways_at(P2::new(x, z), y, BODY_RADIUS);
                for (slot, id) in named.iter_mut().zip(&doors) {
                    *slot = *id;
                }
                let floor_is_there = match b.floor() {
                    Floor::Ground => {
                        floor_at(terrain, x, z, y).is_some_and(|(_, floor)| floor == Floor::Ground)
                    }
                    Floor::Top(of) => top_of_band(terrain, x, z, of).is_some(),
                };
                let wrong = if !floor_is_there {
                    "is on no floor of its block's kind"
                } else if let Some(why) = no_place(terrain, x, z, y, b.floor()) {
                    why
                } else if named != b.doors {
                    "stands in other doorways than its block names"
                } else {
                    continue;
                };
                if found.len() < most {
                    found.push(format!(
                        "block {i} {b:?}: its place ({lx}, {lz}) at ({x:.2}, {y:.2}, {z:.2}) {wrong}"
                    ));
                }
            }
        }
    }
    (asked, found)
}

/// What a walk over the tile `tile` finds missing from `routes` of the
/// ground a making begins from, on `terrain` as the map was made on it
/// (every door open): the lattice points of `seed` ground it asked, the
/// first `most` lacks, a line each, and the blocks a making begins a place
/// in (each once, lowest first). Every lattice point where a making begins a
/// place (`begun_at`) must be a place of the map.
///
/// (`missing` asks steps from places the map has. Ground the map has no
/// place on, and none beside, was asked nothing: a map with half the plate
/// gone walked clean, and so did a map of no block at all. The second read
/// of 2026-12-29.)
pub fn unbegun(
    routes: &Routes,
    terrain: &Terrain,
    seed: &(dyn Fn(f32, f32) -> bool + Sync),
    tile: (i16, i16),
    most: usize,
) -> (u64, Vec<String>, Vec<u32>) {
    let mut asked = 0u64;
    let mut found: Vec<String> = Vec::new();
    let mut begun: Vec<u32> = Vec::new();
    let (ox, oz) = Flood::origin_of(tile);
    for lz in 0..TILE {
        for lx in 0..TILE {
            let (x, z) = point(ox + lx, oz + lz);
            if !(terrain.on_plate(x, z) && seed(x, z)) {
                continue;
            }
            asked += 1;
            let Some((y, floor)) = begun_at(terrain, x, z) else {
                continue;
            };
            match routes.at_floor(ox + lx, oz + lz, floor) {
                Some(block) if begun.last() != Some(&block) => begun.push(block),
                Some(_) => {}
                None if found.len() < most => found.push(format!(
                    "tile {tile:?}: the map has no place at ({x:.2}, {y:.2}, {z:.2}), where a making begins one"
                )),
                None => {}
            }
        }
    }
    begun.sort_unstable();
    begun.dedup();
    (asked, found, begun)
}

/// The lattice points of faces a walk has gone down, a bit each, tile by
/// tile: a tile's bits are laid out when its first point is gone down
/// (thirteen kilobytes), so the faces of the whole plate are fifty megabytes
/// at the most.
#[derive(Default)]
struct GoneDown {
    tiles: HashMap<(i16, i16), Vec<u64>>,
}

impl GoneDown {
    /// Whether the lattice point `(ix, iz)` of a face is to be gone down
    /// from here: it was gone down from nowhere yet. Never a point whose
    /// tile has no number (`tile_of` is for one that has): no ground lies
    /// that far out, and nothing is kept for it.
    fn take(&mut self, ix: i32, iz: i32) -> bool {
        if !super::has_a_tile(ix, iz) {
            return false;
        }
        let (tile, (lx, lz)) = tile_of(ix, iz);
        let bits = self
            .tiles
            .entry(tile)
            .or_insert_with(|| vec![0; (SIDE * SIDE).div_ceil(64)]);
        let bit = usize::from(lz) * SIDE + usize::from(lx);
        let (word, mask) = (bit / 64, 1u64 << (bit % 64));
        let new = bits[word] & mask == 0;
        bits[word] |= mask;
        new
    }
}

/// What a walk over all of `routes` finds, that goes as a making goes, on
/// `terrain` as the map was made on it (every door open): the steps it asked
/// of a creature's feet, and the first `most` faults, a line each. It sets
/// out from the blocks a making begins a place in (`begun`: what `unbegun`
/// gave for every tile of the plate). From a block it goes on into every
/// block a way out of it names, and down every face its places step onto
/// (`entered`: what `missing` gave for every block), from lattice point to
/// lattice point by steps of the feet that do not rise, each point once, as
/// the flood goes down one (`Flood::go_down`: by the lattice's eight steps,
/// so what only a slant across a face comes to is asked of neither);
/// wherever a step comes off the face onto a place, it goes on from that
/// place's block.
///
/// Two things are faults. A place it comes off a face onto that the map
/// lacks: the ground at the foot of a cliff, left out. And a block it never
/// comes to: every place of a made map is come to from a place a making
/// begins at, by steps the feet take or down a face, and every such step
/// from one block into another is carried by a way out; a block that is not
/// come to is one no making made (the top of a roof nothing leads up to, a
/// floor of a house with no stair). Each of the other walks passes such a
/// block when its places are places and its ways out are steps the feet
/// take, and whoever asked the map for the place nearest a spot could be
/// told one of them (the third read of 2026-12-29).
///
/// It is one walk, on one core, over the blocks begun in and the faces
/// stepped onto each in their order, and goes down a face only from a block
/// it has come to: so what it finds does not turn on the order it was
/// handed them in, and a block that no making made is not come to by way of
/// a face that only it steps onto. (Handed the blocks begun in as many cores
/// gathered them, it told of the same places and named other blocks from one
/// run to the next; the fourth read of 2026-12-29.)
pub fn unreached(
    routes: &Routes,
    terrain: &Terrain,
    begun: &[u32],
    entered: &[(u32, i32, i32)],
    most: usize,
) -> (u64, Vec<String>) {
    // In order, both: what it tells of a place the map lacks names the block
    // whose walk came to it first, and that is not to turn on the order the
    // two lists were gathered in (on many cores, as they came).
    let mut entered = entered.to_vec();
    entered.sort_unstable();
    entered.dedup();
    let mut begun = begun.to_vec();
    begun.sort_unstable();
    begun.dedup();
    let mut asked = 0u64;
    let mut found: Vec<String> = Vec::new();
    let mut reached = vec![false; routes.block_count()];
    let mut queue: VecDeque<u32> = VecDeque::new();
    let come_to = |block: u32, reached: &mut Vec<bool>, queue: &mut VecDeque<u32>| {
        if let Some(seen) = reached.get_mut(block as usize) {
            if !*seen {
                *seen = true;
                queue.push_back(block);
            }
        }
    };
    for &block in &begun {
        come_to(block, &mut reached, &mut queue);
    }
    // The lattice points of faces gone down, and the ones to go on from.
    let mut gone_down = GoneDown::default();
    let mut stack: Vec<(i32, i32, f32)> = Vec::new();
    while let Some(i) = queue.pop_front() {
        for way in routes.ways_out(i) {
            come_to(way.to, &mut reached, &mut queue);
        }
        let first = entered.partition_point(|e| e.0 < i);
        for &(_, ex, ez) in entered[first..].iter().take_while(|e| e.0 == i) {
            // Only a point of a face is gone down from (and so only one on
            // the plate: past its edge the ground is the floor, and flat).
            let (x, z) = point(ex, ez);
            if is_face(terrain, x, z) && gone_down.take(ex, ez) {
                stack.push((ex, ez, terrain.ground(x, z)));
            }
            while let Some((ix, iz, y)) = stack.pop() {
                let (x, z) = point(ix, iz);
                let here = Vec3f { x, y, z };
                for (dx, dz) in WAYS {
                    let (nx, nz) = (ix + dx, iz + dz);
                    let (x, z) = point(nx, nz);
                    if !terrain.on_plate(x, z) {
                        continue;
                    }
                    asked += 1;
                    let Some(there) = feet_step(terrain, here, Vec3f { x, y: here.y, z }) else {
                        continue;
                    };
                    let Some((y, floor)) = floor_at(terrain, x, z, there.y) else {
                        continue;
                    };
                    if floor == Floor::Ground && is_face(terrain, x, z) {
                        // On down the face, and never up it.
                        if y <= here.y && gone_down.take(nx, nz) {
                            stack.push((nx, nz, y));
                        }
                        continue;
                    }
                    // Off the face.
                    if !is_place(terrain, x, z, y, floor) {
                        continue;
                    }
                    match routes.at_floor(nx, nz, floor) {
                        Some(block) => come_to(block, &mut reached, &mut queue),
                        None if found.len() < most => {
                            let (fx, fz) = point(ex, ez);
                            found.push(format!(
                                "block {i}: down the face it steps onto at ({fx:.2}, {fz:.2}) the feet come to a place the map lacks, ({x:.2}, {y:.2}, {z:.2})"
                            ));
                        }
                        None => {}
                    }
                }
            }
        }
    }
    for (i, b) in routes.blocks().iter().enumerate() {
        if !reached[i] && found.len() < most {
            found.push(format!(
                "block {i} {b:?}: no walk comes to it from a place a making begins at, by the ways out or down a face"
            ));
        }
    }
    (asked, found)
}

/// The most places on tops one tile is gone through for by `laid_over`: more
/// than thirty floors, each over the whole tile.
const LAID_OVER_MOST: u64 = (SIDE * SIDE * 32) as u64;

/// The blocks of `routes` that lie one over another: two on the ground, or
/// two on one floor, that hold the same lattice point (the first `most`, a
/// line each). A place is in one block; where two hold it, a body there is
/// in either, and a way out that names the one may be read as the other.
pub fn laid_over(routes: &Routes, most: usize) -> Vec<String> {
    let mut found = Vec::new();
    let blocks = routes.blocks();
    let mut on_the_ground = vec![NONE; SIDE * SIDE];
    let mut i = 0;
    while i < blocks.len() {
        let tile = blocks[i].tile;
        let end = i + blocks[i..].iter().take_while(|b| b.tile == tile).count();
        on_the_ground.fill(NONE);
        let mut on_tops: HashMap<(u16, u16, i16), u32> = HashMap::new();
        // A tile whose blocks on tops hold more places than this is one no
        // ground has (floor upon floor, each over the whole tile), and is not
        // gone through point by point: a file made to say so cost as many
        // entries as it claimed places (the third read of 2026-12-29).
        let on_floors: u64 = blocks[i..end]
            .iter()
            .filter(|b| !b.ground)
            .map(|b| u64::from(b.size().0) * u64::from(b.size().1))
            .sum();
        if on_floors > LAID_OVER_MOST {
            if found.len() < most {
                found.push(format!(
                    "tile {tile:?} holds {on_floors} places on tops, more than any ground has"
                ));
            }
            i = end;
            continue;
        }
        for (k, b) in blocks[i..end].iter().enumerate() {
            let k = (i + k) as u32;
            for lz in b.z0..=b.z1.min(TILE as u16 - 1) {
                for lx in b.x0..=b.x1.min(TILE as u16 - 1) {
                    let other = if b.ground {
                        let cell = &mut on_the_ground[usize::from(lz) * SIDE + usize::from(lx)];
                        std::mem::replace(cell, k)
                    } else {
                        on_tops.insert((lx, lz, b.band), k).unwrap_or(NONE)
                    };
                    if other != NONE && found.len() < most {
                        found.push(format!(
                            "blocks {other} and {k} of tile {tile:?} both hold ({lx}, {lz})"
                        ));
                    }
                }
            }
        }
        i = end;
    }
    found
}

/// What `walk` found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Walked {
    /// Places and steps asked.
    pub asked: u64,
    /// Faults found, and whether there were more than could be counted.
    pub faults: u64,
    pub or_more: bool,
    /// The first of them, a line each.
    pub shown: Vec<String>,
}

/// The most faults `walk` counts of one walk over one run of blocks (or one
/// tile), and the most lines it keeps of all of them: the first of each
/// walk, and of those the first in order.
const WALK_COUNTED: usize = 10_000;
const WALK_SHOWN: usize = 20;

/// Every walk over `map`, on `threads` cores, on `open`: the ground as the
/// map was made on it, every door open (`doors_open`). `seed` and `window`
/// are what the making was given. This is what says whether a made map is
/// kept (the tool writes none with a fault), so which walks are run is
/// decided here and nowhere else.
///
/// For what is wrong in the map, whatever it is a map of: no two blocks hold
/// one place (`laid_over`), every place is a place (`places`), and every
/// step inside a block and of a way out is taken (`faults`). And of the map
/// of the whole plate (no window), as a making begun from `seed` ground
/// gives it, for what it lacks and what it has too much of: every step the
/// feet take from a place of it (`missing`); every place a making begins
/// from (`unbegun`); and, in one walk on one core that goes as a making
/// goes, the ground below every face its places step onto, and that every
/// block is come to (`unreached`). A window's map is not asked those three:
/// at the window's edge it lacks whatever lies beyond, by design.
///
/// (This was the tool's own, where no test ran it: turned about, or with the
/// faces `missing` gives never handed to `unreached`, it wrote what it was
/// given and every test passed. The fourth read of 2026-12-29.)
pub fn walk(
    map: &Routes,
    open: &Terrain,
    seed: &(dyn Fn(f32, f32) -> bool + Sync),
    window: Option<(P2, P2)>,
    threads: usize,
) -> Walked {
    const AT_ONCE: usize = 256;
    let whole = window.is_none();
    let total: Mutex<Walked> = Mutex::new(Walked::default());
    let add = |asked: u64, found: Vec<String>| {
        let mut total = total
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        total.asked += asked;
        total.faults += found.len() as u64;
        total.or_more |= found.len() >= WALK_COUNTED;
        // The first lines of each walk, and of those the first in order: the
        // same lines whichever core was done first.
        total.shown.extend(found.into_iter().take(WALK_SHOWN));
        total.shown.sort();
        total.shown.truncate(WALK_SHOWN);
    };
    add(0, laid_over(map, WALK_COUNTED));
    // The lattice points of faces that the blocks' places step onto.
    let onto_faces: Mutex<Vec<(u32, i32, i32)>> = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| loop {
                let first = next.fetch_add(AT_ONCE, Ordering::Relaxed);
                if first >= map.block_count() {
                    break;
                }
                let run = first..(first + AT_ONCE).min(map.block_count());
                let (asked, found) = places(map, open, run.clone(), WALK_COUNTED);
                add(asked, found);
                let (asked, found) = faults(map, open, run.clone(), WALK_COUNTED);
                add(asked, found);
                if whole {
                    let (asked, found, entered) = missing(map, open, run, WALK_COUNTED);
                    add(asked, found);
                    onto_faces
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .extend(entered);
                }
            });
        }
    });
    if whole {
        let tiles = plate_tiles(open);
        let begun: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..threads.max(1) {
                scope.spawn(|| loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&tile) = tiles.get(k) else {
                        break;
                    };
                    let (asked, found, blocks) = unbegun(map, open, seed, tile, WALK_COUNTED);
                    add(asked, found);
                    begun
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .extend(blocks);
                });
            }
        });
        let begun = begun
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let onto_faces = onto_faces
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (asked, found) = unreached(map, open, &begun, &onto_faces, WALK_COUNTED);
        add(asked + map.block_count() as u64, found);
    }
    total
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
    use crate::world::routes::FLOOR_APART;
    use crate::world::water::{River, RiverPoint, Water, Waters};

    /// A lattice point and a floor: a place, whatever tile it is in.
    type Key = (i32, i32, Floor);

    /// The whole ground flooded in one piece, with no tiles: every place, its
    /// height, where each of its eight ways leads, and how many lattice
    /// points of faces were gone down.
    struct Whole {
        y: HashMap<Key, f32>,
        to: HashMap<Key, [Option<Key>; 8]>,
        descended: usize,
    }

    /// `t` flooded in one piece, with no tiles, from every lattice point of
    /// `seed` ground where a making begins a place: by the steps the feet
    /// take from place to place, and down the faces they come onto, from
    /// point to point by steps that do not rise.
    ///
    /// What it shares with the making is the feet (`feet_step`) and which
    /// floor of a point a height is (`floor_at`, held by its own tests in
    /// `routes.rs`: a mistake there is made on both sides here, and no
    /// comparison with this flood shows it). What a face is, what a place is
    /// and where a making begins are written out again here, in numbers, and
    /// asked of none of the making's own functions: a mistake in one of
    /// those is not made twice.
    fn whole(t: &Terrain, seed: &dyn Fn(f32, f32) -> bool) -> Whole {
        // Steeper than sixty degrees, and a thousandth for rounding.
        let steep = |x: f32, z: f32| {
            let (gx, gz) = t.gradient(x, z);
            (gx * gx + gz * gz).sqrt() > 60f32.to_radians().tan() * 1.001
        };
        // No face under it; no top half a metre or less over it that would
        // have a body's feet; clear of everything, for a body 0.4 m round;
        // and over swimming depth, on a top above the floating height.
        let a_place = |x: f32, z: f32, y: f32, floor: Floor| {
            (floor != Floor::Ground || !steep(x, z))
                && t.support(x, z, y, 0.5) <= y + 0.01
                && t.obstacles()
                    .is_free_at(P2::new(x, z), 0.4, Span::on_foot(y))
                && t.float_height(x, z)
                    .is_none_or(|float| floor != Floor::Ground && y > float)
        };
        let mut all = Whole {
            y: HashMap::new(),
            to: HashMap::new(),
            descended: 0,
        };
        let (min_x, min_z) = t.min_corner();
        let extent = t.grid_size() as f32 * t.cell_size();
        let (lo, hi) = (
            super::super::on(min_x, min_z),
            super::super::on(min_x + extent, min_z + extent),
        );
        // The places to step on from, and the points of faces to go down from.
        let mut queue: VecDeque<Key> = VecDeque::new();
        let mut faces: Vec<(i32, i32, f32)> = Vec::new();
        let mut gone_down: HashSet<(i32, i32)> = HashSet::new();
        for iz in lo.1..=hi.1 {
            for ix in lo.0..=hi.0 {
                let (x, z) = point(ix, iz);
                if !(t.on_plate(x, z) && seed(x, z)) {
                    continue;
                }
                // Where a body put on the ground here comes to rest: up
                // onto every top half a metre or less over its feet in turn.
                let mut rest = t.ground(x, z);
                while t.support(x, z, rest, 0.5) > rest {
                    rest = t.support(x, z, rest, 0.5);
                }
                // With room for it there, 0.4 m round, at the height it
                // rests at (its floor may be given a little higher).
                if !t
                    .obstacles()
                    .is_free_at(P2::new(x, z), 0.4, Span::on_foot(rest))
                {
                    continue;
                }
                let Some((y, floor)) = floor_at(t, x, z, rest) else {
                    continue;
                };
                let key = (ix, iz, floor);
                if all.y.contains_key(&key) || !a_place(x, z, y, floor) {
                    continue;
                }
                all.y.insert(key, y);
                queue.push_back(key);
                loop {
                    // A place first; with none left, a point of a face.
                    let place = queue.pop_front();
                    let (ix, iz, y) = match place {
                        Some(k) => (k.0, k.1, all.y[&k]),
                        None => match faces.pop() {
                            Some(face) => face,
                            None => break,
                        },
                    };
                    let (x, z) = point(ix, iz);
                    let here = Vec3f { x, y, z };
                    let mut to = [None; 8];
                    for (w, (dx, dz)) in WAYS.iter().enumerate() {
                        let next = (ix + dx, iz + dz);
                        let (x, z) = point(next.0, next.1);
                        if !t.on_plate(x, z) {
                            continue;
                        }
                        let Some(there) = feet_step(t, here, Vec3f { x, y: here.y, z }) else {
                            continue;
                        };
                        let Some((y, floor)) = floor_at(t, x, z, there.y) else {
                            continue;
                        };
                        if floor == Floor::Ground && steep(x, z) {
                            // From a place, onto the face; from a point of a
                            // face, on down it and never up.
                            if (place.is_some() || y <= here.y) && gone_down.insert(next) {
                                faces.push((next.0, next.1, y));
                            }
                            continue;
                        }
                        let key = (next.0, next.1, floor);
                        if let std::collections::hash_map::Entry::Vacant(new) = all.y.entry(key) {
                            if !a_place(x, z, y, floor) {
                                continue;
                            }
                            new.insert(y);
                            queue.push_back(key);
                        }
                        to[w] = Some(key);
                    }
                    // A step from place to place is a link; one off a face
                    // is none.
                    if let Some(k) = place {
                        all.to.insert(k, to);
                    }
                }
            }
        }
        all.descended = gone_down.len();
        all
    }

    fn anywhere(_: f32, _: f32) -> bool {
        true
    }

    fn quiet(_: &str) {}

    /// The map of `t` seeded everywhere, what making it did, and `t` with
    /// its doors open.
    fn made(t: &Terrain) -> (Routes, Stats, Terrain) {
        let (routes, stats) = make(t, &anywhere, None, 4, &quiet);
        (routes, stats, doors_open(t))
    }

    fn at(x: f32, y: f32, z: f32) -> Vec3f {
        Vec3f { x, y, z }
    }

    /// A box a body stands on.
    fn slab(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Prism {
        Prism {
            flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
            ..Prism::rect(x0, z0, x1, z1, base, top)
        }
    }

    /// A flat plate 32 m square round the origin, which lies in four tiles.
    fn plate(prisms: &[Prism]) -> Terrain {
        Terrain::flat(8, 4.0, 0.0).with_obstacles(Arc::new(
            Obstacles::from_prisms(prisms).expect("good prisms"),
        ))
    }

    /// The map (of the whole plate) holds exactly the places of the flood
    /// made in one piece: as many, each in one block on its floor, and every
    /// step from a place of one block to a place of another is one of a way
    /// out between them. And the making went down as many lattice points of
    /// faces as that flood did.
    fn agrees(routes: &Routes, stats: &Stats, t: &Terrain, all: &Whole) {
        assert_eq!(stats.places as usize, all.y.len(), "as many places");
        assert_eq!(
            stats.descended as usize, all.descended,
            "as many lattice points of faces gone down"
        );
        let area: u64 = routes
            .blocks()
            .iter()
            .map(|b| {
                let (wide, deep) = b.size();
                u64::from(wide) * u64::from(deep)
            })
            .sum();
        assert_eq!(area, stats.places, "every place is in one block");
        assert_eq!(stats.lost_exits, 0);
        let block_of = |k: &Key| {
            routes
                .at_floor(k.0, k.1, k.2)
                .unwrap_or_else(|| panic!("no block holds the place {k:?}"))
        };
        for (k, to) in &all.to {
            let from = block_of(k);
            let (_, (lx, lz)) = tile_of(k.0, k.1);
            let b = routes.block(from).expect("a block");
            assert!(b.holds(lx, lz));
            assert!(
                (routes.height_at(t, b, lx, lz) - all.y[k]).abs() < 1e-4,
                "the place {k:?} is at the height the flood stood at"
            );
            for (w, next) in to.iter().enumerate() {
                let Some(next) = next else {
                    continue;
                };
                let into = block_of(next);
                if into == from {
                    continue;
                }
                let carried = routes.ways_out(from).iter().any(|way| {
                    way.to == into
                        && (w >= 4
                            || (usize::from(way.way) == w
                                && (0..way.len).any(|k| way.place(k) == (lx, lz))))
                });
                assert!(carried, "no way out carries the step {k:?} -> {next:?}");
            }
        }
    }

    /// The map is one a making gives (`Routes::check`), every place of every
    /// block steps to its neighbours in the block and back, and every step of
    /// every way out is one a creature's feet take into the block it names
    /// (`faults`).
    fn sound(routes: &Routes, t: &Terrain) {
        assert_eq!(routes.check(), Ok(()));
        assert_eq!(laid_over(routes, 5), Vec::<String>::new());
        let (asked, found) = faults(routes, t, 0..routes.block_count(), 5);
        assert!(found.is_empty(), "{found:#?}");
        assert!(asked > 0 || routes.block_count() == 0);
        // And every place of it is a place.
        let (asked, found) = places(routes, t, 0..routes.block_count(), 5);
        assert!(found.is_empty(), "{found:#?}");
        assert!(asked > 0 || routes.block_count() == 0);
        // And is one a body rests on, said without `floor_at` or `no_place`:
        // at the place's own height, no top half a metre or less over it
        // holds the point.
        for b in routes.blocks() {
            for lz in b.z0..=b.z1 {
                for lx in b.x0..=b.x1 {
                    let p = routes.place_at(t, b, lx, lz);
                    assert!(
                        t.support(p.x, p.z, p.y, 0.5) <= p.y + 0.01,
                        "the place {p:?} of {b:?} is under a top a body there stands on"
                    );
                }
            }
        }
    }

    /// The blocks a walk from block `from` comes to by the ways out, not
    /// going into those `shut` says no to.
    fn reach(routes: &Routes, from: u32, open: &dyn Fn(&Block) -> bool) -> HashSet<u32> {
        let mut seen = HashSet::from([from]);
        let mut queue = VecDeque::from([from]);
        while let Some(i) = queue.pop_front() {
            for way in routes.ways_out(i) {
                let ok = routes.block(way.to).is_some_and(open);
                if ok && seen.insert(way.to) {
                    queue.push_back(way.to);
                }
            }
        }
        seen
    }

    fn any_block(_: &Block) -> bool {
        true
    }

    /// What the map lacks, of a making begun from `begin`: of the steps the
    /// feet take from its places (`missing`, over every block), of the places
    /// a making begins from (`unbegun`, over every tile of the plate), and of
    /// the ground below the faces its places step onto; and what it has that
    /// no walk comes to from where a making begins (`unreached`).
    fn lacks(
        routes: &Routes,
        open: &Terrain,
        begin: &(dyn Fn(f32, f32) -> bool + Sync),
    ) -> Vec<String> {
        let n = routes.block_count();
        let (_, mut found, entered) = missing(routes, open, 0..n, 5);
        let mut begun = Vec::new();
        for tile in plate_tiles(open) {
            let (_, lines, blocks) = unbegun(routes, open, begin, tile, 5);
            found.extend(lines);
            begun.extend(blocks);
        }
        found.extend(unreached(routes, open, &begun, &entered, 5).1);
        found
    }

    /// What is wrong with the map's places themselves (`places`, over every
    /// block).
    fn misplaced(routes: &Routes, open: &Terrain) -> Vec<String> {
        places(routes, open, 0..routes.block_count(), 5).1
    }

    /// The blocks of a map and the ways out of each, to make another of.
    fn parts(routes: &Routes) -> (Vec<Block>, Vec<Vec<Way>>) {
        let blocks = routes.blocks().to_vec();
        let ways = (0..blocks.len() as u32)
            .map(|i| routes.ways_out(i).to_vec())
            .collect();
        (blocks, ways)
    }

    /// `routes` without the blocks `gone` names, and without the ways out
    /// that led into them.
    fn without(routes: &Routes, gone: &dyn Fn(&Block) -> bool) -> Routes {
        let (blocks, ways) = parts(routes);
        let mut number = vec![NONE; blocks.len()];
        let mut kept = Vec::new();
        for (i, b) in blocks.iter().enumerate() {
            if !gone(b) {
                number[i] = kept.len() as u32;
                kept.push(*b);
            }
        }
        let kept_ways = ways
            .iter()
            .enumerate()
            .filter(|(i, _)| number[*i] != NONE)
            .map(|(_, of_block)| {
                of_block
                    .iter()
                    .filter(|way| number[way.to as usize] != NONE)
                    .map(|way| Way {
                        to: number[way.to as usize],
                        ..*way
                    })
                    .collect()
            })
            .collect();
        Routes::from_parts(kept, kept_ways)
    }

    /// The map of `t` begun everywhere: it is the flood made in one piece,
    /// nothing is wrong in it, and it lacks nothing.
    fn check(t: &Terrain) -> (Routes, Stats, Terrain) {
        let (routes, stats, open) = made(t);
        agrees(&routes, &stats, &open, &whole(&open, &anywhere));
        sound(&routes, &open);
        assert_eq!(lacks(&routes, &open, &anywhere), Vec::<String>::new());
        // And so says the walk of everything that decides whether a map is
        // kept (`walk`), which asked something.
        let walked = walk(&routes, &open, &anywhere, None, 3);
        assert_eq!((walked.faults, walked.or_more), (0, false), "{walked:#?}");
        assert!(walked.asked > 0 || routes.block_count() == 0);
        (routes, stats, open)
    }

    #[test]
    fn an_open_plate_is_one_block_a_tile() {
        let (routes, stats, t) = check(&plate(&[]));
        // 160 lattice points a side, 80 in each of two tiles.
        assert_eq!(stats.places, 160 * 160);
        assert_eq!((stats.descended, stats.crowded), (0, 0));
        assert_eq!((stats.tiles, routes.block_count()), (4, 4));
        assert_eq!(stats.rounds, 1);
        for b in routes.blocks() {
            assert_eq!(b.size(), (80, 80));
            assert!(b.ground && b.doors == [NO_DOOR; 2]);
        }
        // To the tile beside it each way, and to the one across the corner.
        assert_eq!((routes.way_count(), stats.one_way), (12, 0));
        for i in 0..4 {
            let lens: Vec<u16> = routes.ways_out(i).iter().map(|w| w.len).collect();
            assert_eq!(lens.iter().filter(|&&l| l == 80).count(), 2, "{lens:?}");
            assert_eq!(lens.iter().filter(|&&l| l == 1).count(), 1, "{lens:?}");
        }
        let home = routes.locate(&t, at(-8.0, 0.0, -8.0)).expect("a block");
        assert_eq!(reach(&routes, home, &any_block).len(), 4);
        // Nobody stands in the air over it, or off it.
        assert_eq!(routes.locate(&t, at(-8.0, 3.0, -8.0)), None);
        assert_eq!(routes.locate(&t, at(40.0, 0.0, 0.0)), None);
        assert_eq!(routes.locate(&t, at(f32::NAN, 0.0, 0.0)), None);
    }

    #[test]
    fn a_wall_parts_the_blocks_and_a_gap_in_it_joins_them() {
        // A wall from edge to edge: nothing leads from one side to the other.
        let (routes, _, t) = check(&plate(&[Prism::rect(-0.2, -17.0, 0.2, 17.0, 0.0, 3.0)]));
        let west = routes.locate(&t, at(-8.0, 0.0, 1.0)).expect("west of it");
        let east = routes.locate(&t, at(8.0, 0.0, 1.0)).expect("east of it");
        assert!(!reach(&routes, west, &any_block).contains(&east));
        assert_eq!(routes.locate(&t, at(0.07, 0.0, 1.0)), None, "in the wall");
        assert_eq!(routes.locate(&t, at(0.47, 0.0, 1.0)), None, "against it");
        // The same wall with a gap two bodies wide.
        let (routes, _, t) = check(&plate(&[
            Prism::rect(-0.2, -17.0, 0.2, -0.8, 0.0, 3.0),
            Prism::rect(-0.2, 0.8, 0.2, 17.0, 0.0, 3.0),
        ]));
        let west = routes.locate(&t, at(-8.0, 0.0, 1.0)).expect("west of it");
        let east = routes.locate(&t, at(8.0, 0.0, 1.0)).expect("east of it");
        assert!(reach(&routes, west, &any_block).contains(&east));
        assert!(
            routes.locate(&t, at(0.07, 0.0, 0.03)).is_some(),
            "in the gap"
        );
    }

    /// A stair in the west tiles up to a deck that runs east over the tile
    /// line, clear of the ground under it. The east tiles do not reach their
    /// part of the deck from their own ground: they are flooded again from
    /// where the west tiles stepped onto it.
    #[test]
    fn a_deck_reached_from_the_next_tile_is_flooded_from_there() {
        let mut prisms: Vec<Prism> = (0..6)
            .map(|k| {
                let x = -8.6 + 0.6 * k as f32;
                slab(x, -1.0, x + 0.6, 1.0, 0.0, 0.4 * (k + 1) as f32)
            })
            .collect();
        prisms.push(slab(-5.0, -1.0, 6.0, 1.0, 2.2, 2.4));
        let (routes, stats, t) = check(&plate(&prisms));
        assert_eq!(stats.rounds, 2);
        let ground = routes.locate(&t, at(-12.0, 0.0, 0.5)).expect("the ground");
        let deck = routes.locate(&t, at(3.0, 2.4, 0.5)).expect("the deck");
        let under = routes
            .locate(&t, at(3.0, 0.0, 0.5))
            .expect("under the deck");
        assert!(routes.block(ground).is_some_and(|b| b.ground));
        assert!(routes
            .block(deck)
            .is_some_and(|b| !b.ground && b.band == band(2.4)));
        assert_ne!(deck, under);
        let from_ground = reach(&routes, ground, &any_block);
        assert!(from_ground.contains(&deck) && from_ground.contains(&under));
        // Off the deck's edge is a step down that is not taken back up.
        assert!(stats.one_way > 0);
        assert!(reach(&routes, deck, &any_block).contains(&under));
        // Half way up the stair.
        assert!(routes.locate(&t, at(-7.1, 1.2, 0.5)).is_some());
        assert_eq!(
            routes.locate(&t, at(-7.1, 0.0, 0.5)),
            None,
            "inside the stair"
        );
    }

    #[test]
    fn a_doorway_is_blocks_of_its_own_that_name_the_door() {
        // A room with one door in its west wall.
        let prisms = [
            Prism::rect(3.8, 3.8, 4.2, 7.3, 0.0, 3.0),
            Prism::rect(3.8, 8.7, 4.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 11.8, 12.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 3.8, 12.2, 4.2, 0.0, 3.0),
            Prism::rect(11.8, 3.8, 12.2, 12.2, 0.0, 3.0),
            Prism::door(3.9, 7.3, 4.1, 8.7, 0.0, 2.2),
        ];
        let (routes, stats, t) = check(&plate(&prisms));
        assert!(stats.door_blocks > 0);
        let outside = routes.locate(&t, at(0.0, 0.0, 8.0)).expect("outside");
        let inside = routes.locate(&t, at(8.0, 0.0, 8.0)).expect("in the room");
        let doorway = routes
            .locate(&t, at(4.07, 0.0, 8.03))
            .expect("in the doorway");
        assert_eq!(routes.block(doorway).map(|b| b.doors), Some([0, NO_DOOR]));
        for i in [outside, inside] {
            assert_eq!(routes.block(i).map(|b| b.doors), Some([NO_DOOR; 2]));
        }
        // In by the door, and no other way.
        assert!(reach(&routes, outside, &any_block).contains(&inside));
        let no_doorways = |b: &Block| b.doors == [NO_DOOR; 2];
        assert!(!reach(&routes, outside, &no_doorways).contains(&inside));
        assert!(!reach(&routes, inside, &no_doorways).contains(&outside));
        // The map is made with the door open, whatever it stands as: from
        // the ground with its door shut, and from the ground with it open.
        assert!(t.obstacles().is_open(0));
        let shut = plate(&prisms);
        assert!(
            !shut.obstacles().is_open(0),
            "a world begins with its doors shut"
        );
        assert_eq!(make(&shut, &anywhere, None, 2, &quiet).0, routes);
        assert_eq!(make(&t, &anywhere, None, 2, &quiet).0, routes);

        // The doors a block names are all the map knows of doors, and the
        // walk asks them of the ground (`places`): a map that names no door
        // in the doorway, another door, one more, or the door where it is
        // not, is no map of this ground.
        let (blocks, ways) = parts(&routes);
        let named = |block: u32, doors: [u16; 2]| {
            let mut other = blocks.clone();
            other[block as usize].doors = doors;
            let map = Routes::from_parts(other, ways.clone());
            assert_eq!(map.check(), Ok(()));
            misplaced(&map, &t)
        };
        assert_eq!(named(doorway, [0, NO_DOOR]), Vec::<String>::new());
        for (block, doors) in [
            (doorway, [NO_DOOR; 2]),
            (doorway, [7, NO_DOOR]),
            (doorway, [0, 1]),
            (outside, [0, NO_DOOR]),
        ] {
            let found = named(block, doors);
            assert!(
                found.iter().any(|line| line.contains("other doorways")),
                "{doors:?}: {found:?}"
            );
        }
    }

    /// A leaf wider than the making looks for (`DOORWAY_REACH` from its
    /// middle, either way): by its end the making names no door. The walk
    /// asks the doors of the grid of what stands near each place, and finds
    /// the place: such a map is not written.
    #[test]
    fn a_leaf_wider_than_the_making_looks_for_is_found_by_the_walk() {
        let (routes, _, t) = made(&plate(&[Prism::door(-9.0, -0.1, 9.0, 0.1, 0.0, 2.2)]));
        let near = routes
            .locate(&t, at(1.07, 0.0, 0.03))
            .expect("by its middle");
        assert_eq!(routes.block(near).map(|b| b.doors), Some([0, NO_DOOR]));
        let (x, z) = point(42, 0);
        assert!(x > DOORWAY_REACH && x < 9.0, "{x}");
        let far = routes.locate(&t, at(x, 0.0, z)).expect("by its end");
        assert_eq!(routes.block(far).map(|b| b.doors), Some([NO_DOOR; 2]));
        let found = misplaced(&routes, &t);
        assert!(
            found.iter().any(|line| line.contains("other doorways")),
            "{found:?}"
        );
        // Block by block: the one by the leaf's middle names the door, out
        // to as far as the making looked, and the walk finds the door at
        // every place of it; the one by its end names none, and is told of.
        let asked = |block: u32| places(&routes, &t, block as usize..block as usize + 1, 5).1;
        let b = routes.block(near).expect("a block");
        let (reaches, _) = point(b.lattice(b.x1, b.z0).0, 0);
        assert!(
            reaches > DOORWAY_REACH - 0.5,
            "the block by the middle runs out to {reaches}"
        );
        assert_eq!(asked(near), Vec::<String>::new());
        let found = asked(far);
        assert!(
            !found.is_empty() && found.iter().all(|line| line.contains("other doorways")),
            "{found:?}"
        );
    }

    /// The low ground west of x = -4, a plateau ten metres up east of x = 0,
    /// and a face between them that the slope rule lets nobody up.
    fn cliff() -> Terrain {
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| (0..=8).map(|ix| if ix >= 4 { 10.0 } else { 0.0 }))
            .collect();
        Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground")
    }

    /// Nothing of the map stands on a face. The feet do walk down one (every
    /// step there leads only down), and the flood goes down it after them
    /// with no place on it: the ground above the face and the ground below
    /// it are both in the map, and no way out leads from the one to the
    /// other.
    #[test]
    fn nothing_stands_on_a_face() {
        let (routes, stats, t) = check(&cliff());
        let low = routes.locate(&t, at(-10.0, 0.0, 1.0)).expect("below");
        let high = routes.locate(&t, at(8.0, 10.0, 1.0)).expect("above");
        let (x, z) = point(-10, 5);
        assert!(
            (-4.0..0.0).contains(&x) && is_face(&t, x, z),
            "a lattice point on the face"
        );
        assert_eq!(routes.locate(&t, at(x, t.ground(x, z), z)), None);
        assert_eq!(routes.at_floor(-10, 5, Floor::Ground), None);
        // A face ends where the plate does: past its edge the ground is the
        // floor, flat, and no walk goes down it.
        assert!(is_face(&t, x, 15.9) && !is_face(&t, x, 16.1));
        for b in routes.blocks() {
            for (lx, lz) in [(b.x0, b.z0), (b.x1, b.z1), (b.x0, b.z1), (b.x1, b.z0)] {
                let p = routes.place_at(&t, b, lx, lz);
                assert!(!is_face(&t, p.x, p.z), "{p:?}");
            }
        }
        assert!(!reach(&routes, high, &any_block).contains(&low));
        assert!(!reach(&routes, low, &any_block).contains(&high));
        assert_eq!(stats.one_way, 0);
        // The feet do take the step down it, from the plateau's edge.
        let edge = at(point(0, 5).0, 10.0, z);
        assert!(routes.locate(&t, edge).is_some());
        let down = feet_step(&t, edge, at(point(-1, 5).0, 10.0, z)).expect("a step down");
        assert!(down.y < 9.9, "{down:?}");
        // And the flood went down it after them: every lattice point of the
        // face, twenty columns of it the plate's whole length, each once.
        assert_eq!(stats.descended, 20 * 160);
    }

    /// The height of the highest place the map holds (asked at each block's
    /// corners).
    fn highest(routes: &Routes, t: &Terrain) -> f32 {
        routes
            .blocks()
            .iter()
            .flat_map(|b| [(b.x0, b.z0), (b.x1, b.z1), (b.x0, b.z1), (b.x1, b.z0)].map(|c| (b, c)))
            .map(|(b, (lx, lz))| routes.height_at(t, b, lx, lz))
            .fold(f32::MIN, f32::max)
    }

    /// An animal put below a cliff only: the map does not hold the top of
    /// it, and no face is gone down. Put on top only: the map holds the
    /// ground below as well, since that is ground the feet come down to.
    #[test]
    fn the_map_is_kept_to_ground_a_walk_comes_to() {
        let t = cliff();
        let below = |x: f32, _: f32| x < -6.0;
        let (routes, stats) = make(&t, &below, None, 4, &quiet);
        assert!(routes.locate(&t, at(-10.0, 0.0, 1.0)).is_some());
        assert_eq!(routes.locate(&t, at(8.0, 10.0, 1.0)), None);
        assert!(highest(&routes, &t) < 0.5);
        assert_eq!(stats.descended, 0);
        agrees(&routes, &stats, &t, &whole(&t, &below));
        // Nor a low rock up there, though a top may be a place anywhere: the
        // flood begins only from ground an animal may be put on, and no step
        // leads up to that rock.
        let rock = cliff().with_obstacles(Arc::new(
            Obstacles::from_prisms(&[slab(6.0, -1.0, 8.0, 1.0, 9.0, 10.3)]).expect("a good prism"),
        ));
        let (routes, _) = make(&rock, &below, None, 4, &quiet);
        assert!(routes.locate(&rock, at(-10.0, 0.0, 1.0)).is_some());
        assert_eq!(routes.locate(&rock, at(7.07, 10.3, 0.03)), None);
        assert!(highest(&routes, &rock) < 0.5);
        // And the walk does not ask for it: a making begins a place only
        // where an animal may be put (`unbegun` asks that ground and no
        // other), and no step leads up to the rock.
        assert_eq!(lacks(&routes, &rock, &below), Vec::<String>::new());
        let (routes, _) = make(&rock, &anywhere, None, 4, &quiet);
        assert!(
            routes.locate(&rock, at(7.07, 10.3, 0.03)).is_some(),
            "begun from up there, the rock is stepped onto"
        );
        // Put on top only: down the face, every lattice point of it, and the
        // ground at its foot flooded from where the feet come off it.
        let above = |x: f32, _: f32| x > 2.0;
        let (routes, stats) = make(&t, &above, None, 4, &quiet);
        assert!(routes.locate(&t, at(8.0, 10.0, 1.0)).is_some());
        assert!(
            routes.locate(&t, at(-10.0, 0.0, 1.0)).is_some(),
            "the ground at the cliff's foot"
        );
        assert_eq!(stats.descended, 20 * 160);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &above), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &above));
        // It is the map of the plate begun everywhere: the same places, cut
        // into the same blocks.
        assert_eq!(routes, make(&t, &anywhere, None, 4, &quiet).0);
        let (routes, _) = make(&t, &below, None, 4, &quiet);
        assert_eq!(lacks(&routes, &t, &below), Vec::<String>::new());
    }

    /// A cliff with its face in one tile and the ground the feet come down
    /// to in the next: what one tile's walk down a face comes to is the next
    /// tile's to flood from, and a walk that leaves a tile still on the face
    /// goes on in the next.
    #[test]
    fn a_walk_down_a_face_is_handed_on_to_the_next_tile() {
        // High ground west of x = -4, and the face down from it to x = 0:
        // its last lattice column lies in the west tiles, and the low ground
        // begins with the first column of the east ones.
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| (0..=8).map(|ix| if ix <= 3 { 10.0 } else { 0.0 }))
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground");
        let (last, first) = (point(-1, 5), point(0, 5));
        assert!(is_face(&t, last.0, last.1) && !is_face(&t, first.0, first.1));
        assert_ne!(tile_of(-1, 5).0, tile_of(0, 5).0);
        let above = |x: f32, _: f32| x < -6.0;
        let (routes, stats) = make(&t, &above, None, 4, &quiet);
        assert_eq!((stats.rounds, stats.lost_exits), (2, 0));
        assert_eq!(stats.descended, 20 * 160);
        assert!(
            routes.locate(&t, at(8.0, 0.0, 1.0)).is_some(),
            "the ground at the foot, in the next tile"
        );
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &above), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &above));
        // A window of the west tiles alone: the walk comes off the face onto
        // ground outside the window. That ground was never the window's, and
        // is not counted as lost.
        let west = Some((P2::new(-15.0, -15.0), P2::new(-1.0, 15.0)));
        let (part, stats) = make(&t, &above, west, 4, &quiet);
        assert_eq!(
            (stats.tiles, stats.descended, stats.lost_exits),
            (2, 20 * 160, 0)
        );
        assert_eq!(part.locate(&t, at(8.0, 0.0, 1.0)), None);
        sound(&part, &t);
        // The other way round (`cliff`): the high ground in the east tiles,
        // and the face, from its first step, in the west ones.
        let t = cliff();
        assert_ne!(tile_of(-1, 5).0, tile_of(0, 5).0);
        let above = |x: f32, _: f32| x > 2.0;
        let (routes, stats) = make(&t, &above, None, 4, &quiet);
        assert_eq!((stats.rounds, stats.lost_exits), (2, 0));
        assert_eq!(stats.descended, 20 * 160);
        assert!(routes.locate(&t, at(-10.0, 0.0, 1.0)).is_some());
        // A window of the east tiles alone: the walk down the face leaves
        // it, and nothing of it is lost by that.
        let east = Some((P2::new(1.0, -15.0), P2::new(15.0, 15.0)));
        let (routes, stats) = make(&t, &above, east, 4, &quiet);
        assert_eq!((stats.tiles, stats.descended, stats.lost_exits), (2, 0, 0));
        assert_eq!(routes.locate(&t, at(-10.0, 0.0, 1.0)), None);
        sound(&routes, &t);
    }

    /// A stair built up the cliff, from the low ground to the plateau, with
    /// an animal put below only. The feet walk up it and step off its last
    /// tread onto the plateau: the plateau is ground a creature comes to, and
    /// is in the map, joined to the ground below by the stair. (Kept to a
    /// bound read off the ground's triangles, as it once was, the map ended
    /// at the stair's last tread.)
    #[test]
    fn ground_only_a_built_way_leads_to_is_in_the_map() {
        let below = |x: f32, _: f32| x < -6.0;
        // No stair: the plateau is not come to.
        let (bare, _) = make(&cliff(), &below, None, 4, &quiet);
        assert_eq!(bare.locate(&cliff(), at(8.0, 10.0, 0.5)), None);
        // Twenty-five treads of 0.4 m, 0.6 m deep, from x = -15 to the
        // plateau's edge at x = 0, ten metres up.
        let stair: Vec<Prism> = (0..25)
            .map(|k| {
                let x = -15.0 + 0.6 * k as f32;
                slab(x, -1.0, x + 0.6, 1.0, 0.0, 0.4 * (k + 1) as f32)
            })
            .collect();
        let t = cliff().with_obstacles(Arc::new(
            Obstacles::from_prisms(&stair).expect("good prisms"),
        ));
        let (routes, stats) = make(&t, &below, None, 4, &quiet);
        let open = doors_open(&t);
        sound(&routes, &open);
        assert_eq!(lacks(&routes, &open, &below), Vec::<String>::new());
        agrees(&routes, &stats, &open, &whole(&open, &below));
        // Up the stair to its last tread, and off it onto the plateau.
        let head = routes
            .locate(&open, at(-0.33, 10.0, 0.03))
            .expect("the last tread");
        let low = routes.locate(&open, at(-15.5, 0.0, 5.0)).expect("below");
        let top = routes
            .locate(&open, at(8.0, 10.0, 0.5))
            .expect("the plateau");
        let from_below = reach(&routes, low, &any_block);
        assert!(from_below.contains(&head) && from_below.contains(&top));
        // And back down by the stair. The face beside it is gone down from
        // the plateau's edge, and no way out leads down it.
        assert!(reach(&routes, top, &any_block).contains(&low));
        assert!(stats.descended > 0);
    }

    /// Three doors side by side: a body between them stands in all three
    /// doorways, a block names two, and the making counts the place.
    #[test]
    fn a_place_in_more_doorways_than_a_block_names_is_counted() {
        let doors = [
            Prism::door(-0.75, -0.1, -0.25, 0.1, 0.0, 2.2),
            Prism::door(-0.25, -0.1, 0.25, 0.1, 0.0, 2.2),
            Prism::door(0.25, -0.1, 0.75, 0.1, 0.0, 2.2),
        ];
        let (routes, stats, t) = check(&plate(&doors));
        assert!(stats.crowded > 0);
        let between = routes
            .locate(&t, at(0.07, 0.0, 0.03))
            .expect("between them");
        assert_eq!(routes.block(between).map(|b| b.doors), Some([0, 1]));
        // One door alone crowds nobody.
        let (_, stats, _) = check(&plate(&doors[..1]));
        assert_eq!(stats.crowded, 0);
    }

    /// The highest ground the feet come to from the lattice points of `seed`
    /// ground, by every step they take clean, with no rule about faces (on
    /// bare ground: one floor to a point).
    fn feet_climb_to(t: &Terrain, seed: &dyn Fn(f32, f32) -> bool) -> f32 {
        let (min_x, min_z) = t.min_corner();
        let extent = t.grid_size() as f32 * t.cell_size();
        let (lo, hi) = (
            super::super::on(min_x, min_z),
            super::super::on(min_x + extent, min_z + extent),
        );
        let mut seen: HashSet<(i32, i32)> = HashSet::new();
        let mut stack: Vec<(i32, i32, f32)> = Vec::new();
        for iz in lo.1..=hi.1 {
            for ix in lo.0..=hi.0 {
                let (x, z) = point(ix, iz);
                if t.on_plate(x, z) && seed(x, z) && seen.insert((ix, iz)) {
                    stack.push((ix, iz, t.ground(x, z)));
                }
            }
        }
        let mut highest = f32::MIN;
        while let Some((ix, iz, y)) = stack.pop() {
            highest = highest.max(y);
            let (x, z) = point(ix, iz);
            let here = Vec3f { x, y, z };
            for (dx, dz) in WAYS {
                let next = (ix + dx, iz + dz);
                let (x, z) = point(next.0, next.1);
                if !t.on_plate(x, z) || seen.contains(&next) {
                    continue;
                }
                if let Some(there) = feet_step(t, here, Vec3f { x, y: here.y, z }) {
                    seen.insert(next);
                    stack.push((next.0, next.1, there.y));
                }
            }
        }
        highest
    }

    /// A pyramid whose four sides are faces of 65 degrees. Nobody walks up a
    /// side. The crests between the sides rise at 56 degrees, and feet that
    /// zigzag across a crest climb it step by step: by every step the feet
    /// take, a walk begun on the ground round it goes to the top. The flood
    /// goes down a face and never up one, and does not.
    #[test]
    fn the_flood_does_not_climb_the_crest_between_two_faces() {
        let heights: Vec<f32> = (0..=8i32)
            .flat_map(|iz| {
                (0..=8i32).map(move |ix| {
                    let ring = (ix - 4).abs().max((iz - 4).abs()) as f32;
                    (17.12 - 8.56 * ring).max(0.0)
                })
            })
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground");
        let round_it = |x: f32, z: f32| x.abs().max(z.abs()) > 8.5;
        let climbed = feet_climb_to(&t, &round_it);
        assert!(
            climbed > 15.0,
            "the feet no longer zigzag up a crest ({climbed} m): the rule that a walk on a face goes only down holds nothing here"
        );
        let (routes, stats) = make(&t, &round_it, None, 4, &quiet);
        assert!(highest(&routes, &t) < 0.5, "{} m", highest(&routes, &t));
        assert!(routes.locate(&t, at(-12.0, 0.0, 3.0)).is_some());
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &round_it), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &round_it));
    }

    /// A hillside rising one in two, laid so that the lattice's columns have
    /// their ground on the edge between two bands of height (to the last
    /// digit a float holds, which steps onto it from either side do not
    /// agree on), with a slab on it whose top is a step over the ground
    /// along one such column. Told apart by the height a step
    /// happened to end at, a spot on such a column was two places, and its
    /// blocks lay one over the other; a spot beside the slab was a place a
    /// body could step to and not stand on.
    #[test]
    fn a_spot_is_one_place_whatever_height_a_step_onto_it_ends_at() {
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| (0..=8).map(|ix| 200.09 + 0.5 * (-16.0 + 4.0 * ix as f32)))
            .collect();
        let hill = Terrain::from_heights(8, 4.0, [0.0; 3], 0.0, heights).expect("a ground");
        let (x, z) = point(0, 3);
        assert!(
            (hill.ground(x, z) / FLOOR_APART).fract() > 0.499
                && (hill.ground(x, z) / FLOOR_APART).fract() < 0.501,
            "column 0 lies on a band's edge: {}",
            hill.ground(x, z)
        );
        let step = slab(-3.0, -1.0, 3.0, 1.0, 195.0, hill.ground(x, z) + STEP_UP);
        let t = hill.with_obstacles(Arc::new(
            Obstacles::from_prisms(&[step]).expect("a good prism"),
        ));
        let (routes, stats, t) = check(&t);
        // One place a lattice point on the bare hillside, and on the slab's
        // top the places of one more floor; no point twice on one floor.
        let on_the_ground: u64 = routes
            .blocks()
            .iter()
            .filter(|b| b.ground)
            .map(|b| u64::from(b.size().0) * u64::from(b.size().1))
            .sum();
        assert!(
            on_the_ground <= 160 * 160,
            "{on_the_ground} places on the ground"
        );
        assert!(
            on_the_ground > 150 * 160,
            "{on_the_ground} places on the ground"
        );
        assert!(stats.places > on_the_ground, "the slab's top is walked too");
        // Up the hill beside the slab and down it again, every way.
        let low = routes
            .locate(&t, at(-12.0, hill_at(&t, -12.0), 8.0))
            .expect("below");
        let high = routes
            .locate(&t, at(12.0, hill_at(&t, 12.0), 8.0))
            .expect("above");
        assert!(reach(&routes, low, &any_block).contains(&high));
        assert!(reach(&routes, high, &any_block).contains(&low));
    }

    fn hill_at(t: &Terrain, x: f32) -> f32 {
        t.ground(x, 8.0)
    }

    #[test]
    fn nothing_stands_in_swimming_depth() {
        // A dish four metres deep round (8, -8), full to the brim.
        let heights: Vec<f32> = (0..=16)
            .flat_map(|iz| {
                (0..=16).map(move |ix| {
                    let (x, z) = (-16.0 + 2.0 * ix as f32, -16.0 + 2.0 * iz as f32);
                    let from = ((x - 8.0f32).powi(2) + (z + 8.0f32).powi(2)).sqrt();
                    (from - 6.0).clamp(-4.0, 0.0)
                })
            })
            .collect();
        let lake = Waters::new(vec![Water {
            name: "the pond".into(),
            center: [8.0, -8.0],
            level: 0.0,
            radius: 8.0,
        }])
        .expect("a water");
        let t = Terrain::from_heights(16, 2.0, [0.0; 3], -20.0, heights)
            .expect("a ground")
            .with_waters(Arc::new(lake));
        let (routes, _, t) = check(&t);
        assert!(
            routes.locate(&t, at(-8.0, 0.0, 8.0)).is_some(),
            "dry ground"
        );
        let (x, z) = point(40, -40);
        assert!(
            t.float_height(x, z).is_some(),
            "the middle is swimming depth"
        );
        assert_eq!(routes.locate(&t, at(x, t.ground(x, z), z)), None);
        // Whatever the map holds is waded at the most.
        for b in routes.blocks() {
            for (lx, lz) in [(b.x0, b.z0), (b.x1, b.z1), (b.x0, b.z1), (b.x1, b.z0)] {
                let p = routes.place_at(&t, b, lx, lz);
                assert!(t.float_height(p.x, p.z).is_none(), "{p:?}");
            }
        }
        // Nor on a slab that lies on the bed: over swimming depth a place
        // is on a top above the floating height, and this one is 3.6 m
        // under the surface. A body put there rests on it, so a making asks.
        // (Every top over water in a test stood clear of it, and with "above
        // the floating height" taken out of the rule every test passed: the
        // fifth read of 2026-12-29.)
        let sunk = slab(7.0, -9.0, 9.0, -7.0, -4.2, -3.6);
        let with_a_slab = t.clone().with_obstacles(Arc::new(
            Obstacles::from_prisms(&[sunk]).expect("a good prism"),
        ));
        let (under, _, with_a_slab) = check(&with_a_slab);
        let (ix, iz) = super::super::on(8.0, -8.0);
        let (x, z) = point(ix, iz);
        assert_eq!(
            with_a_slab.support(x, z, with_a_slab.ground(x, z), 0.5),
            -3.6
        );
        assert!(with_a_slab
            .float_height(x, z)
            .is_some_and(|float| float > -3.6));
        assert_eq!(begun_at(&with_a_slab, x, z), None);
        assert_eq!(
            no_place(&with_a_slab, x, z, -3.6, Floor::Top(band(-3.6))),
            Some("is where no body stands")
        );
        assert_eq!(under.at_floor(ix, iz, Floor::Top(band(-3.6))), None);
        assert_eq!(under.block_count(), routes.block_count());
        // And the shore is waded as far as the feet go: begun on dry ground
        // only, every spot of the bed where a body stands with its head out
        // is a place of the map.
        let dry = |x: f32, z: f32| t.ground(x, z) >= 0.0;
        let (routes, _) = make(&t, &dry, None, 4, &quiet);
        let mut waded = 0;
        for iz in -80..80 {
            for ix in -80..80 {
                let (x, z) = point(ix, iz);
                let ground = t.ground(x, z);
                if ground >= 0.0
                    || t.float_height(x, z).is_some()
                    || !stands(&t, x, z, ground, Floor::Ground)
                {
                    continue;
                }
                waded += 1;
                assert!(
                    routes.locate(&t, at(x, ground, z)).is_some(),
                    "({x}, {z}) is waded, {} m deep, and is no place",
                    -ground
                );
            }
        }
        assert!(waded > 50, "{waded} spots waded");
    }

    /// A channel of deep water from one edge of the plate to the other, and
    /// an animal put west of it only: no step crosses the water, so the east
    /// bank is not in the map.
    #[test]
    fn water_no_walk_crosses_parts_the_map() {
        // Four metres deep in the middle, its banks shelving one in one.
        let heights: Vec<f32> = (0..=16i32)
            .flat_map(|_| {
                (0..=16i32).map(|ix| (((ix - 8).abs() - 3) as f32 * 2.0).clamp(-4.0, 0.0))
            })
            .collect();
        let channel = Waters::new(vec![Water {
            name: "the channel".into(),
            center: [0.0, 0.0],
            level: 0.0,
            radius: 40.0,
        }])
        .expect("a water");
        let t = Terrain::from_heights(16, 2.0, [0.0; 3], -20.0, heights)
            .expect("a ground")
            .with_waters(Arc::new(channel));
        assert!(t.float_height(0.07, 0.03).is_some(), "the middle is swum");
        assert!(t.float_height(-10.0, 0.0).is_none() && t.float_height(10.0, 0.0).is_none());
        let west = |x: f32, _: f32| x < -6.0;
        let (routes, stats) = make(&t, &west, None, 4, &quiet);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &west), Vec::<String>::new());
        assert!(routes.locate(&t, at(-10.0, 0.0, 1.0)).is_some());
        assert_eq!(routes.locate(&t, at(10.0, 0.0, 1.0)), None, "the east bank");
        assert_eq!((stats.descended, stats.lost_exits), (0, 0));
        // The west shore is waded in from, as far as the feet go: a place
        // over a metre deep, on a triangle of the ground whose middle is
        // swum.
        let (x, z) = point(-25, 5);
        assert!((-5.0..-4.8).contains(&x) && t.ground(x, z) < -1.0);
        assert!(t.float_height(x, z).is_none(), "waded");
        assert!(routes.locate(&t, at(x, t.ground(x, z), z)).is_some());
        // Begun only in the deep middle, a making begins nothing: no walk
        // sets out from where a body swims.
        let middle = |x: f32, _: f32| x.abs() < 4.0;
        let (routes, stats) = make(&t, &middle, None, 4, &quiet);
        assert_eq!((routes.block_count(), stats.places), (0, 0));
        // Put on both banks, both are in the map, and apart in it.
        let (routes, _) = make(&t, &anywhere, None, 4, &quiet);
        let west_bank = routes.locate(&t, at(-10.0, 0.0, 1.0)).expect("west");
        let east_bank = routes.locate(&t, at(10.0, 0.0, 1.0)).expect("east");
        assert!(!reach(&routes, west_bank, &any_block).contains(&east_bank));
    }

    /// A ford: a channel of deep water from one edge of the plate to the
    /// other, and across it a ridge a metre under the water that the feet
    /// wade. The ridge runs along an edge of the ground's triangles, and the
    /// middle of every triangle that touches it is swimming depth. The map
    /// holds the ford and the far bank, joined to the near one. (Kept to a
    /// bound read off the triangles' middles, as it once was, the map stopped
    /// at the water and the far bank was missing, with nothing said.)
    #[test]
    fn a_ford_waded_between_deep_triangles_is_in_the_map() {
        let heights: Vec<f32> = (0..=16i32)
            .flat_map(|iz| {
                (0..=16i32).map(move |ix| match (ix - 8).abs() {
                    3.. => 0.0,
                    _ if iz == 8 => -1.0,
                    _ => -2.0,
                })
            })
            .collect();
        let channel = Waters::new(vec![Water {
            name: "the channel".into(),
            center: [0.0, 0.0],
            level: 0.0,
            radius: 40.0,
        }])
        .expect("a water");
        let t = Terrain::from_heights(16, 2.0, [0.0; 3], -20.0, heights)
            .expect("a ground")
            .with_waters(Arc::new(channel));
        // The feet wade it, bank to bank, along the ridge.
        let (from, to) = (super::super::on(-8.0, 0.0).0, super::super::on(8.0, 0.0).0);
        let (x, z) = point(from, 0);
        let mut here = at(x, t.ground(x, z), z);
        let mut deepest = 0.0f32;
        for ix in from + 1..=to {
            let (x, z) = point(ix, 0);
            here = feet_step(&t, here, at(x, here.y, z))
                .unwrap_or_else(|| panic!("no step to ({x}, {z}) from {here:?}"));
            deepest = deepest.min(here.y);
        }
        assert!(deepest < -1.0 && deepest > -1.3, "{deepest}");
        // And every triangle beside the ridge is swimming depth at its middle.
        assert!(t.float_height(-3.33, 0.67).is_some() && t.float_height(-2.67, -0.67).is_some());
        // Begun west of the water only, the map holds the ford and the east
        // bank, and a walk over its blocks goes from bank to bank.
        let west = |x: f32, _: f32| x < -6.0;
        let (routes, stats) = make(&t, &west, None, 4, &quiet);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &west), Vec::<String>::new());
        assert_eq!(misplaced(&routes, &t), Vec::<String>::new());
        assert_eq!(stats.lost_exits, 0);
        let west_bank = routes.locate(&t, at(-10.0, 0.0, 1.0)).expect("west");
        let east_bank = routes.locate(&t, at(10.0, 0.0, 1.0)).expect("east");
        assert!(reach(&routes, west_bank, &any_block).contains(&east_bank));
        assert!(reach(&routes, east_bank, &any_block).contains(&west_bank));
        // The deep water either side of the ridge is no place.
        let (x, z) = point(0, 8);
        assert!(t.float_height(x, z).is_some());
        assert_eq!(routes.locate(&t, at(x, t.ground(x, z), z)), None);
    }

    /// A ford in a rapid. A river's surface is no plane over a triangle of
    /// the ground: it falls along the river's line, and bends where two
    /// stretches of the line meet. So an edge of the ground can lie in
    /// swimming depth at both its corners and be waded between them, where
    /// the surface has come down and the bed has not yet. The feet cross
    /// there, and the flood with them: the far bank is in the map, and
    /// joined. (A bound read off the triangles' corners, which the map was
    /// once kept to, stopped at such an edge on the Coldrun's rapid: the
    /// zone's map came out 257 places short; 2026-12-29.)
    #[test]
    fn a_ford_in_a_rapid_between_two_swum_corners_is_in_the_map() {
        // The river runs east along z = 0. Its surface stands at 2.5 as far
        // as x = -3, comes down to 0.5 by x = -1, and is level from there to
        // its mouth in a pool.
        let level = |x: f32| (0.5 + (-1.0 - x)).clamp(0.5, 2.5);
        // The bed: along the line every corner of the ground lies 1.6 m under
        // the surface; the two rows either side are a shelf half a metre
        // under; beyond those the banks stand a metre clear of it.
        let heights: Vec<f32> = (0..=16i32)
            .flat_map(|iz| {
                (0..=16i32).map(move |ix| {
                    let under = match (iz - 8).abs() {
                        0 => 1.6,
                        1 | 2 => 0.5,
                        _ => -1.0,
                    };
                    level((ix - 8) as f32 * 2.0) - under
                })
            })
            .collect();
        let waters = Waters::new(vec![Water {
            name: "the pool".into(),
            center: [14.0, 0.0],
            level: 0.5,
            radius: 3.0,
        }])
        .expect("a pool")
        .with_rivers(vec![River {
            name: "the rapid".into(),
            width: 20.0,
            points: [(-3.0, 2.5), (-1.0, 0.5), (13.0, 0.5)]
                .into_iter()
                .map(|(x, level)| RiverPoint {
                    at: [x, 0.0],
                    level,
                    speed: 0.5,
                })
                .collect(),
        }])
        .expect("a river");
        let t = Terrain::from_heights(16, 2.0, [0.0; 3], -20.0, heights)
            .expect("a ground")
            .with_waters(Arc::new(waters));
        // Along the line every corner is swum, and every spot between two
        // corners but on the one edge the rapid ends over.
        for ix in 0..=16 {
            let x = (ix - 8) as f32 * 2.0;
            assert!(t.float_height(x, 0.0).is_some(), "the corner at {x}");
            if ix < 16 {
                let swum = (1..10).all(|k| t.float_height(x + k as f32 * 0.2, 0.0).is_some());
                assert_eq!(swum, ix != 7, "the edge east of {x}");
            }
        }
        assert!(t.float_height(-1.0, 0.0).is_none(), "the ford");
        // Begun on the north bank only, the map holds the ford and the south
        // bank, and a walk over its blocks goes from bank to bank.
        let north = |_: f32, z: f32| z > 5.0;
        let (routes, stats) = make(&t, &north, None, 4, &quiet);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &north), Vec::<String>::new());
        assert_eq!(misplaced(&routes, &t), Vec::<String>::new());
        assert_eq!(stats.lost_exits, 0);
        let on_bank = |z: f32| routes.locate(&t, at(0.5, t.ground(0.5, z), z));
        let north_bank = on_bank(9.0).expect("north");
        let south_bank = on_bank(-9.0).expect("south");
        assert!(reach(&routes, north_bank, &any_block).contains(&south_bank));
        assert!(reach(&routes, south_bank, &any_block).contains(&north_bank));
        // The deep line either side of the ford is no place.
        assert_eq!(routes.locate(&t, at(4.0, t.ground(4.0, 0.0), 0.0)), None);
    }

    /// A place by a corner. The bed shelves down from the west to one corner
    /// of the ground's triangles, still waded, and falls away from it into
    /// swimming depth along every edge that leaves it eastward: a lattice
    /// step along any of them, a body swims. A hand east of the corner a
    /// body still stands, on a triangle none of whose edges is waded a
    /// lattice step from the corner. The feet step onto that triangle by the
    /// corner, and the place is in the map. (A bound read off the triangles'
    /// edges, which the map was once kept to, left it out.)
    #[test]
    fn a_place_by_a_waded_corner_every_edge_falls_away_from_is_in_the_map() {
        // West of x = -2 dry; the column at x = -2 a metre under; the corner
        // at (0, 0) 1.15 m under; every other corner from x = 0 east 3.15 m.
        let heights: Vec<f32> = (0..=16i32)
            .flat_map(|iz| {
                (0..=16i32).map(move |ix| match ix {
                    ..=6 => 0.4,
                    7 => -1.0,
                    8 if iz == 8 => -1.15,
                    _ => -3.15,
                })
            })
            .collect();
        let pond = Waters::new(vec![Water {
            name: "the pond".into(),
            center: [0.0, 0.0],
            level: 0.0,
            radius: 40.0,
        }])
        .expect("a water");
        let t = Terrain::from_heights(16, 2.0, [0.0; 3], -20.0, heights)
            .expect("a ground")
            .with_waters(Arc::new(pond));
        // The corner is waded; a lattice step from it along each edge that
        // leaves it eastward is swum; the lattice point a hand east of it is
        // waded.
        assert!(t.float_height(0.0, 0.0).is_none(), "the corner");
        for (x, z) in [(CELL, 0.0), (0.0, CELL), (0.0, -CELL)] {
            assert!(t.float_height(x, z).is_some(), "({x}, {z})");
        }
        let (x, z) = point(0, 0);
        assert!(x > 0.0 && z > 0.0 && x + z < 0.2, "east of the corner");
        assert!(t.float_height(x, z).is_none(), "waded");
        let west = |x: f32, _: f32| x < -6.0;
        let (routes, stats) = make(&t, &west, None, 4, &quiet);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &west), Vec::<String>::new());
        assert_eq!(misplaced(&routes, &t), Vec::<String>::new());
        assert_eq!(stats.lost_exits, 0);
        let by_the_corner = routes
            .locate(&t, at(x, t.ground(x, z), z))
            .expect("the place");
        let shore = routes.locate(&t, at(-10.0, 0.4, 1.0)).expect("the shore");
        assert!(reach(&routes, shore, &any_block).contains(&by_the_corner));
    }

    /// Two faces that meet in a fold: the ground comes down a face from the
    /// west level into the fold, and goes up a steeper one to a higher level
    /// in the east. A walk comes down the west face and goes no further: not
    /// up the east face, and not on from that face to the level above it.
    #[test]
    fn a_walk_leaves_a_face_only_downhill() {
        let heights: Vec<f32> = (0..=4).flat_map(|_| [6.0, 6.0, 0.0, 10.0, 10.0]).collect();
        let t = Terrain::from_heights(4, 2.0, [0.0; 3], -20.0, heights).expect("a ground");
        let west = |x: f32, _: f32| x < -2.0;
        let (routes, stats) = make(&t, &west, None, 2, &quiet);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &west), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &west));
        assert!(
            routes.locate(&t, at(-3.0, 6.0, 0.5)).is_some(),
            "the west level"
        );
        // Down the west face into the fold, every lattice point of it (ten
        // columns, forty rows long), and onto the first column beyond the
        // fold's bottom, which lies a hair lower than the last of the west
        // face; and no further: the next step goes up the east face, and the
        // feet do not take it. That eleventh column lies in the east tiles,
        // which hold no place, and is counted all the same. (A tile with no
        // place was dropped before what its flood did was counted, and this
        // read ten columns; the fourth read of 2026-12-29.)
        assert_eq!(stats.descended, 11 * 40);
        assert_eq!(stats.tiles, 2, "the west tiles alone hold a place");
        assert!(highest(&routes, &t) < 6.5, "{}", highest(&routes, &t));
        assert_eq!(
            routes.locate(&t, at(3.0, 10.0, 0.5)),
            None,
            "the east level, up a face"
        );
        // Begun up there as well, it is in the map.
        let (routes, _) = make(&t, &anywhere, None, 2, &quiet);
        assert!(routes.locate(&t, at(3.0, 10.0, 0.5)).is_some());
    }

    /// A ridge that is a face on both sides, with ground beyond it that
    /// falls away lower than the ground before it. No foot goes up the near
    /// face, so no walk crosses it: the ground beyond is not ground a walk
    /// comes to, and is not in the map. (A bound read off the triangles'
    /// middles, which the map was once kept to, went over it corner to
    /// corner: the middle of a triangle with one corner on the crest and two
    /// at the foot lies a third of the way up, under the middle of the slope
    /// that comes down to the foot; the third read of 2026-12-29.)
    #[test]
    fn a_ridge_that_is_a_face_on_both_sides_is_not_crossed() {
        // Down a slope of 50 degrees to the ridge's foot, up 7.2 m in one
        // cell (61 degrees), down 7.6 m in the next, and level beyond.
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| [4.8, 4.8, 4.8, 0.0, 7.2, -0.4, -0.4, -0.4, -0.4])
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground");
        let west = |x: f32, _: f32| x < -10.0;
        let (routes, stats) = make(&t, &west, None, 2, &quiet);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &west), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &west));
        // The foot is the bottom of a fold: the first lattice column of the
        // near face lies a hair lower than the last of the slope, and the
        // feet step down onto it. That column is gone down, and no more.
        assert_eq!(stats.descended, 160);
        assert!(highest(&routes, &t) < 5.0, "{}", highest(&routes, &t));
        assert!(routes
            .locate(&t, at(-6.0, t.ground(-6.0, 0.5), 0.5))
            .is_some());
        assert_eq!(routes.locate(&t, at(10.0, -0.4, 0.5)), None, "beyond");
        // Begun beyond it as well, that ground is in the map, and apart.
        let (routes, _) = make(&t, &anywhere, None, 2, &quiet);
        let near = routes.locate(&t, at(-12.0, 4.8, 0.5)).expect("before");
        let far = routes.locate(&t, at(10.0, -0.4, 0.5)).expect("beyond");
        assert!(!reach(&routes, near, &any_block).contains(&far));
    }

    /// The ground of a pass. West of the line where z = x the ground is low
    /// and level, and rises to that line at 50 degrees, which the feet walk.
    /// Along the line the ground is at 0. East of it every other triangle
    /// climbs on to a crest at 5.2 m, and every other one falls from a corner
    /// on the line straight down a face to a floor at -12 m.
    fn pass() -> Terrain {
        let heights: Vec<f32> = (0..=8i32)
            .flat_map(|iz| {
                (0..=8i32).map(move |ix| match iz - ix {
                    ..=-1 => -4.8,
                    0 => 0.0,
                    1 => 5.2,
                    _ => -12.0,
                })
            })
            .collect();
        Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground")
    }

    /// Over a pass and down a face: the feet walk up the steep floor to a
    /// corner on the line, step over it onto the face beyond (the step ends
    /// a hand higher than it began, going down the face it lands on) and go
    /// down that face to the floor at its foot. That floor is ground a
    /// creature comes to, and is in the map: the flood goes down the face
    /// after the feet. (The middle of the face beyond the pass lies higher
    /// than the middle of the floor before it, one of its corners being the
    /// crest: kept to a bound read off the triangles' middles, as it once
    /// was, the map stopped at the pass, the floor beyond was left out, and
    /// no walk said so. The third read of 2026-12-29.)
    #[test]
    fn the_ground_at_the_foot_of_a_face_beyond_a_pass_is_in_the_map() {
        let t = pass();
        // The feet go over it: from the floor west of the corner at the
        // origin, up onto the face east of it, and on down.
        let from = point(0, -1);
        let over = point(-1, 0);
        assert!(!is_face(&t, from.0, from.1) && is_face(&t, over.0, over.1));
        let here = at(from.0, t.ground(from.0, from.1), from.1);
        let there = feet_step(&t, here, at(over.0, here.y, over.1)).expect("over the pass");
        assert!(
            there.y > here.y,
            "the step rises: {} to {}",
            here.y,
            there.y
        );
        let next = point(-2, 1);
        let on = feet_step(&t, there, at(next.0, there.y, next.1)).expect("down the face");
        assert!(on.y < there.y);
        // Begun west of the pass only, the map holds the floor beyond it.
        let west = |x: f32, z: f32| z - x < -6.0;
        let (routes, stats) = make(&t, &west, None, 4, &quiet);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &west), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &west));
        assert_eq!(stats.lost_exits, 0);
        assert!(
            stats.descended > 100,
            "{} lattice points of faces gone down",
            stats.descended
        );
        let before = routes.locate(&t, at(10.0, -4.8, -6.0)).expect("before");
        let beyond = routes.locate(&t, at(-10.0, -12.0, 6.0)).expect("beyond");
        // No way out leads down the face: a walk over the ways out does not
        // come from the one to the other.
        assert!(!reach(&routes, before, &any_block).contains(&beyond));
        // Nothing of it stands on the faces between.
        assert!(highest(&routes, &t) < 0.5, "{}", highest(&routes, &t));
    }

    /// The walk over a made map goes down every face its places step onto
    /// (`missing` gives the points, `unreached` goes down from them): a map
    /// without the ground at a face's foot is told so, though no place of it
    /// stands on the face and no step is taken on from there.
    #[test]
    fn a_map_without_the_ground_below_a_face_is_told_of() {
        let t = pass();
        let west = |x: f32, z: f32| z - x < -6.0;
        let (routes, _) = make(&t, &west, None, 4, &quiet);
        assert_eq!(lacks(&routes, &t, &west), Vec::<String>::new());
        // The floor beyond the pass taken out of it, every block.
        let cut = without(&routes, &|b| routes.height_at(&t, b, b.x0, b.z0) < -6.0);
        assert!(cut.block_count() > 0 && cut.block_count() < routes.block_count());
        assert_eq!(cut.locate(&t, at(-10.0, -12.0, 6.0)), None, "left out");
        // What is left is sound, and no step from a place of it comes to a
        // place it lacks: the steps over the pass end on a face.
        sound(&cut, &t);
        let n = cut.block_count();
        let (asked, found, entered) = missing(&cut, &t, 0..n, 50);
        assert!(asked > 0 && found.is_empty(), "{found:?}");
        assert!(!entered.is_empty(), "its places step onto the face");
        // Down the face from there, the feet come to ground it lacks.
        let mut begun = Vec::new();
        for tile in plate_tiles(&t) {
            let (_, lines, blocks) = unbegun(&cut, &t, &west, tile, 5);
            assert_eq!(lines, Vec::<String>::new());
            begun.extend(blocks);
        }
        let (asked, found) = unreached(&cut, &t, &begun, &entered, 50);
        assert!(asked > 800, "{asked} steps asked down the faces");
        assert!(
            !found.is_empty()
                && found
                    .iter()
                    .all(|line| line.contains("come to a place the map lacks")),
            "{found:?}"
        );
        // The same walk again says the same, whatever order it is given the
        // points in; and given none, it goes down nothing and finds nothing.
        let mut turned = entered.clone();
        turned.reverse();
        assert_eq!(unreached(&cut, &t, &begun, &turned, 50), (asked, found));
        assert_eq!(unreached(&cut, &t, &begun, &[], 50), (0, Vec::new()));
        // Only a point of a face is gone down from: given a point of the
        // open floor, or one off the plate, the walk asks nothing.
        let (ix, iz) = super::super::on(10.0, -6.0);
        assert!(!is_face(&t, point(ix, iz).0, point(ix, iz).1));
        let no_faces = [
            (begun[0], ix, iz),
            (begun[0], 1_000_000, 0),
            (begun[0], i32::MAX, 7),
        ];
        assert_eq!(unreached(&cut, &t, &begun, &no_faces, 50), (0, Vec::new()));
        // A face is gone down only from a block the walk has come to: begun
        // nowhere, it comes to no block, goes down nothing, and every block
        // is one no walk comes to.
        let (asked, found) = unreached(&cut, &t, &[], &entered, 1_000);
        assert_eq!((asked, found.len()), (0, n));
        assert!(found
            .iter()
            .all(|line| line.contains("no walk comes to it")));
    }

    /// A mesa: level ground round it, a level top, and four sides that are
    /// faces of 65 degrees. The crests between the sides rise at 56 degrees,
    /// and feet that zigzag across a crest climb it: by every step the feet
    /// take, a walk begun on the ground round it comes to the top. The flood
    /// does not, and neither does the walk that follows a made map down its
    /// faces: no step either takes on a face rises, so the top is no ground
    /// they come to, and a map without it lacks nothing.
    #[test]
    fn the_walk_down_a_face_does_not_climb_the_crest_between_two() {
        let heights: Vec<f32> = (0..=8i32)
            .flat_map(|iz| {
                (0..=8i32).map(move |ix| match (ix - 4).abs().max((iz - 4).abs()) {
                    0 | 1 => 17.12,
                    2 => 8.56,
                    _ => 0.0,
                })
            })
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground");
        let round_it = |x: f32, z: f32| x.abs().max(z.abs()) > 12.5;
        let climbed = feet_climb_to(&t, &round_it);
        assert!(
            climbed > 17.0,
            "the feet no longer zigzag up a crest ({climbed} m): this test holds nothing"
        );
        let (routes, stats) = make(&t, &round_it, None, 4, &quiet);
        sound(&routes, &t);
        assert_eq!(routes.locate(&t, at(0.07, 17.12, 0.03)), None, "the top");
        assert!(highest(&routes, &t) < 0.5, "{} m", highest(&routes, &t));
        assert_eq!(lacks(&routes, &t, &round_it), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &round_it));
        // Begun on the top only, the top is in the map, and so is the ground
        // round the mesa, come down to: the flood goes down all four sides.
        let on_top = |x: f32, z: f32| x.abs().max(z.abs()) < 3.0;
        let (routes, stats) = make(&t, &on_top, None, 4, &quiet);
        assert!(routes.locate(&t, at(0.07, 17.12, 0.03)).is_some());
        assert!(
            routes.locate(&t, at(-14.0, 0.0, 3.0)).is_some(),
            "the ground round it"
        );
        assert!(stats.descended > 10_000, "{}", stats.descended);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &on_top), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &on_top));
    }

    /// The walk asks every place of every block what the making asked before
    /// it kept one (`places`): a block the steps never ask about (one place,
    /// no way out) in the middle of a wall, a block on a floor that is not
    /// there, and a block on a face are each found.
    #[test]
    fn the_walk_asks_every_place_what_the_making_asked() {
        let (routes, _, t) = check(&plate(&[Prism::rect(-0.2, -17.0, 0.2, 17.0, 0.0, 3.0)]));
        let (blocks, ways) = parts(&routes);
        // Each block added lies in the last tile, after its blocks, so the
        // numbers the ways out go by stay as they are.
        let with = |extra: Block| {
            let mut blocks = blocks.clone();
            let mut ways = ways.clone();
            assert_eq!(blocks.last().map(|b| b.tile), Some(extra.tile));
            blocks.push(extra);
            ways.push(Vec::new());
            let map = Routes::from_parts(blocks, ways);
            assert_eq!(map.check(), Ok(()));
            let n = map.block_count();
            // The steps find nothing: no step is asked of such a block.
            assert_eq!(faults(&map, &t, 0..n, 5).1, Vec::<String>::new());
            assert_eq!(laid_over(&map, 5), Vec::<String>::new());
            places(&map, &t, 0..n, 5).1
        };
        // In the wall.
        let (tile, (lx, lz)) = tile_of(0, 40);
        let (x, z) = point(0, 40);
        assert!(
            !stands(&t, x, z, 0.0, Floor::Ground),
            "({x}, {z}) is in the wall"
        );
        let lone = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let found = with(lone);
        assert!(
            found
                .iter()
                .any(|line| line.contains("where no body stands")),
            "{found:?}"
        );
        // On a floor seven bands up, over open ground, where no top is.
        let (tile, (lx, lz)) = tile_of(40, 40);
        let floating = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ground: false,
            band: 7,
            ..lone
        };
        let found = with(floating);
        assert!(
            found
                .iter()
                .any(|line| line.contains("no floor of its block's kind")),
            "{found:?}"
        );
        // On a face: half way down the cliff, where a body has room and the
        // feet only pass on their way down.
        let t = cliff();
        let (x, z) = point(-10, 5);
        assert!(is_face(&t, x, z) && stands(&t, x, z, t.ground(x, z), Floor::Ground));
        let (tile, (lx, lz)) = tile_of(-10, 5);
        let on_the_face = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ..lone
        };
        let map = Routes::from_parts(vec![on_the_face], vec![Vec::new()]);
        assert_eq!(map.check(), Ok(()));
        let found = places(&map, &t, 0..1, 5).1;
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("is on a face"), "{found:?}");
        // Every place of a block is asked, and not its first alone: a row of
        // thirteen that runs from open ground into a pillar, as no making
        // cuts one. Its first eight places are places; the next two are too
        // near the pillar for a body, and the last three are in it.
        let t = plate(&[Prism::rect(4.0, 4.0, 6.0, 6.0, 0.0, 3.0)]);
        let (tile, (lx, lz)) = tile_of(10, 25);
        let row = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx + 12,
            z1: lz,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let (x, z) = point(10, 25);
        assert!(
            stands(&t, x, z, 0.0, Floor::Ground),
            "its first place is one"
        );
        let map = Routes::from_parts(vec![row], vec![Vec::new()]);
        assert_eq!(map.check(), Ok(()));
        let (asked, found) = places(&map, &t, 0..1, 20);
        assert_eq!(asked, 13);
        assert_eq!(found.len(), 5, "{found:?}");
        assert!(
            found
                .iter()
                .all(|line| line.contains("where no body stands")),
            "{found:?}"
        );
    }

    /// A block laid across the edge of a slab a step high, as no making cuts
    /// one: three places by three, the slab's edge between its second column
    /// and its third. From the place in its middle the corner steps toward
    /// the slab end on the slab's top, inside the block's own rectangle, and
    /// the map has no place there. `missing` asks the corner steps inside a
    /// block of every place of it, the ones in its middle too (the straight
    /// steps inside a block are `faults`', which tells of the same block
    /// that its places do not step to each other).
    #[test]
    fn a_corner_step_inside_a_block_is_asked_of_every_place() {
        let t = plate(&[slab(4.0, -17.0, 17.0, 17.0, 0.0, 0.3)]);
        // The lattice column west of the slab's edge and the first one on it.
        let (edge, _) = point(20, 0);
        assert!((4.0..4.2).contains(&edge), "{edge}");
        let (tile, (lx, lz)) = tile_of(19, 25);
        let across = Block {
            tile,
            x0: lx - 1,
            z0: lz - 1,
            x1: lx + 1,
            z1: lz + 1,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let map = Routes::from_parts(vec![across], vec![Vec::new()]);
        assert_eq!(map.check(), Ok(()));
        let found = missing(&map, &t, 0..1, 200).1;
        // Ways 4 and 5 are the corner steps toward the slab, (1, 1) and
        // (1, -1); the place they are taken from is the block's middle.
        assert_eq!((WAYS[4], WAYS[5]), ((1, 1), (1, -1)));
        for way in [4, 5] {
            let told =
                format!("the step by way {way} from ({lx}, {lz}) comes to a place the map lacks");
            let lines: Vec<&String> = found.iter().filter(|line| line.contains(&told)).collect();
            assert_eq!(lines.len(), 1, "{told}: {found:?}");
            assert!(lines[0].contains(", 0.30, "), "onto the slab: {}", lines[0]);
        }
        // And the block is no block: its places do not step to each other.
        assert!(!faults(&map, &t, 0..1, 5).1.is_empty());
        // The making's own blocks of that ground are walked without a word.
        check(&t);
    }

    /// A doorstep: a floor a hand high, walled in on three sides, whose open
    /// edge lies along a line of the lattice to the last digit of a float,
    /// or a hair to either side of it. A step onto that line from the ground
    /// ends a hair off the lattice point, and by that hair on the ground
    /// beside the doorstep where the point itself is on it. However the hair
    /// falls, and whichever way the edge faces, the doorstep is come onto
    /// from the ground and left again, and no place lies on the ground under
    /// it. (Coldrun's doorsteps end on such a line. Taken as it ended, the
    /// step made a place on the ground under the doorstep's edge; with that
    /// refused and nothing in its stead, the counting house, the harbour
    /// master's, the chapel and the Watch house were in the map and no walk
    /// came into them from the street: the making of 2026-12-29.)
    #[test]
    fn a_doorstep_whose_edge_lies_on_a_lattice_line_is_stepped_onto() {
        let mut edge_points_on_the_step = 0;
        let mut steps_split_from_their_point = 0;
        for along_z in [true, false] {
            for inward in [-1.0f32, 1.0] {
                for hair in [-1e-4f32, -1e-5, -1e-6, 0.0, 1e-6, 1e-5, 1e-4] {
                    // The lattice line the edge lies on, and the edge.
                    let row = if inward < 0.0 { 10 } else { -10 };
                    let line = if along_z {
                        point(0, row).1
                    } else {
                        point(row, 0).0
                    };
                    let edge = line + hair;
                    let back = 6.0 * inward;
                    // Across the edge `u`, along the way in `v`.
                    let rect = |u0: f32, v0: f32, u1: f32, v1: f32, base: f32, top: f32| {
                        let (v0, v1) = (v0.min(v1), v0.max(v1));
                        if along_z {
                            Prism::rect(u0, v0, u1, v1, base, top)
                        } else {
                            Prism::rect(v0, u0, v1, u1, base, top)
                        }
                    };
                    let prisms = [
                        Prism {
                            flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
                            ..rect(-3.0, edge, 3.0, back, 0.0, 0.16)
                        },
                        rect(-3.4, edge, -3.0, back + 0.4 * inward, 0.0, 3.0),
                        rect(3.0, edge, 3.4, back + 0.4 * inward, 0.0, 3.0),
                        rect(-3.4, back, 3.4, back + 0.4 * inward, 0.0, 3.0),
                    ];
                    let t = plate(&prisms);
                    let what = format!("along z {along_z}, inward {inward}, hair {hair}");
                    // Begun on the ground before the doorstep only.
                    let before = move |x: f32, z: f32| {
                        let v = if along_z { z } else { x };
                        (v - edge) * inward < -2.0
                    };
                    let (routes, stats) = make(&t, &before, None, 4, &quiet);
                    sound(&routes, &t);
                    assert_eq!(lacks(&routes, &t, &before), Vec::<String>::new(), "{what}");
                    agrees(&routes, &stats, &t, &whole(&t, &before));
                    let spot = |v: f32, y: f32| {
                        if along_z {
                            at(0.07, y, v)
                        } else {
                            at(v, y, 0.03)
                        }
                    };
                    let street = routes
                        .locate(&t, spot(edge - 4.0 * inward, 0.0))
                        .unwrap_or_else(|| panic!("{what}: the ground before it"));
                    let step = routes
                        .locate(&t, spot(edge + 3.0 * inward, 0.16))
                        .unwrap_or_else(|| panic!("{what}: the doorstep"));
                    assert!(
                        reach(&routes, street, &any_block).contains(&step),
                        "{what}: onto it"
                    );
                    assert!(
                        reach(&routes, step, &any_block).contains(&street),
                        "{what}: off it"
                    );
                    // No place on the ground where the feet of a body rest
                    // on the doorstep.
                    for iz in -80..80 {
                        for ix in -80..80 {
                            let (x, z) = point(ix, iz);
                            if t.support(x, z, 0.0, STEP_UP) > 0.01 {
                                assert_eq!(
                                    routes.at_floor(ix, iz, Floor::Ground),
                                    None,
                                    "{what}: ({x}, {z}) is under the doorstep"
                                );
                            }
                        }
                    }
                    // The lattice point on the line, in the middle of the edge.
                    let (ix, iz) = if along_z { (0, row) } else { (row, 0) };
                    let (x, z) = point(ix, iz);
                    let on_the_step = t.support(x, z, 0.0, STEP_UP) > 0.01;
                    edge_points_on_the_step += usize::from(on_the_step);
                    // The step straight onto that point from the ground
                    // before it: where it ends on the ground and the point
                    // itself is on the doorstep, the hair has come between
                    // them.
                    let before_it = row - inward as i32;
                    let (fx, fz) = if along_z {
                        point(0, before_it)
                    } else {
                        point(before_it, 0)
                    };
                    let there = feet_step(&t, at(fx, 0.0, fz), at(x, 0.0, z));
                    let split = on_the_step && there.is_some_and(|there| there.y < 0.01);
                    steps_split_from_their_point += usize::from(split);
                }
            }
        }
        // Some of those edges held the line's own points, and some did not
        // (half the hairs lie each way, and the four with none fall as the
        // floats do).
        assert!(
            (10..=18).contains(&edge_points_on_the_step),
            "{edge_points_on_the_step} of 28"
        );
        // And the case all this is for did come up: a step that ended on the
        // ground beside a point that is on the doorstep. (If the feet's sums
        // ever change so that it does not, this test holds nothing.)
        assert!(
            steps_split_from_their_point > 0,
            "no step ended on the ground beside a point on the doorstep"
        );
    }

    /// `routes` with one more block, which lies in the last tile of it: after
    /// its blocks, so the numbers the ways out go by stay as they are.
    fn with_a_block(routes: &Routes, extra: Block) -> Routes {
        let (mut blocks, mut ways) = parts(routes);
        assert_eq!(blocks.last().map(|b| b.tile), Some(extra.tile));
        blocks.push(extra);
        ways.push(Vec::new());
        let map = Routes::from_parts(blocks, ways);
        assert_eq!(map.check(), Ok(()));
        map
    }

    /// A slab a step high. On it the feet stand on its top, and that is the
    /// place the map has there. The bare ground under it is there all the
    /// same, and a body "has room" on it, standing in the slab: a block that
    /// says a place is on the ground there is told of. (It was not, until
    /// the third read of 2026-12-29: every other walk passed it too.)
    #[test]
    fn the_ground_under_a_slab_a_step_high_is_no_place() {
        let (routes, _, t) = check(&plate(&[slab(4.0, 4.0, 6.0, 6.0, 0.0, 0.3)]));
        let (ix, iz) = super::super::on(5.0, 5.0);
        let (x, z) = point(ix, iz);
        let on_it = routes.locate(&t, at(x, 0.3, z)).expect("on the slab");
        assert_eq!(routes.block(on_it).map(|b| b.ground), Some(false));
        assert_eq!(routes.at_floor(ix, iz, Floor::Ground), None);
        let (tile, (lx, lz)) = tile_of(ix, iz);
        let under = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let map = with_a_block(&routes, under);
        let n = map.block_count();
        assert_eq!(faults(&map, &t, 0..n, 5).1, Vec::<String>::new());
        assert_eq!(laid_over(&map, 5), Vec::<String>::new());
        let found = places(&map, &t, 0..n, 5).1;
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("no floor of its block's kind"),
            "{found:?}"
        );
    }

    /// A box three metres high with nothing leading up it. The making has no
    /// place on its top. A block that holds all of the top is a block of
    /// places a body stands at, on a top that is there, stepping to each
    /// other as the feet do, with no step off it that the feet take clean:
    /// only that no walk comes to it tells it from a made one (`unreached`).
    #[test]
    fn a_roof_that_nothing_leads_up_to_is_told_of() {
        let (routes, _, t) = check(&plate(&[slab(4.0, 4.0, 6.0, 6.0, 0.0, 3.0)]));
        let of = band(3.0);
        // Every lattice point the top holds.
        let (lo, hi) = (super::super::on(3.5, 3.5), super::super::on(6.5, 6.5));
        let held: Vec<(i32, i32)> = (lo.1..=hi.1)
            .flat_map(|iz| (lo.0..=hi.0).map(move |ix| (ix, iz)))
            .filter(|(ix, iz)| {
                let (x, z) = point(*ix, *iz);
                top_of_band(&t, x, z, of).is_some()
            })
            .collect();
        let (first, last) = (held[0], held[held.len() - 1]);
        assert_eq!(
            held.len() as i32,
            (last.0 - first.0 + 1) * (last.1 - first.1 + 1)
        );
        assert!(held.len() >= 81, "{} lattice points on the top", held.len());
        for (ix, iz) in &held {
            assert_eq!(
                routes.at_floor(*ix, *iz, Floor::Top(of)),
                None,
                "no place up there"
            );
        }
        let (tile, (x0, z0)) = tile_of(first.0, first.1);
        let (_, (x1, z1)) = tile_of(last.0, last.1);
        let roof = Block {
            tile,
            x0,
            z0,
            x1,
            z1,
            ground: false,
            band: of,
            doors: [NO_DOOR; 2],
        };
        let map = with_a_block(&routes, roof);
        sound(&map, &t);
        assert_eq!(misplaced(&map, &t), Vec::<String>::new());
        let found = lacks(&map, &t, &anywhere);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("no walk comes to it"), "{found:?}");
        // Asked by itself: it is the one block no walk comes to, and every
        // block of the made map is come to from where a making begins.
        let begun: Vec<u32> = (0..routes.block_count() as u32)
            .filter(|i| routes.block(*i).is_some_and(|b| b.ground))
            .collect();
        assert_eq!(unreached(&map, &t, &begun, &[], 5).1.len(), 1);
        assert_eq!(unreached(&routes, &t, &begun, &[], 5), (0, Vec::new()));
        assert_eq!(
            unreached(&routes, &t, &[], &[], 1_000).1.len(),
            routes.block_count()
        );
    }

    /// Three planks at one lattice point: one that holds it, and two a few
    /// millimetres higher whose edges end a hair from it. A step along the
    /// first comes to rest on it, within a step's rounding of the second,
    /// and the place is on the second's floor, at its height; from that
    /// height the third lies within a step's rounding in its turn, on the
    /// next floor up. A walk that asks for the place again by its height is
    /// told the third's floor, and faults a map made as the making makes it:
    /// the walks ask by the floor they know (`Routes::at_floor`).
    #[test]
    fn a_floor_is_asked_for_by_what_it_is_and_not_by_its_height() {
        let (x, z) = point(0, 0);
        let planks = [
            slab(-1.0, -1.0, 1.0, 1.0, 0.0, 0.112),
            slab(x + 0.002, -1.0, 1.0, 1.0, 0.0, 0.121),
            slab(x + 0.003, -1.0, 1.0, 1.0, 0.0, 0.1255),
        ];
        let t = plate(&planks);
        // At the point: the feet rest on the first; the floor that is called
        // is the second's; and asked again at the second's height, the
        // third's.
        assert_eq!(t.support(x, z, 0.0, STEP_UP), 0.112);
        let (y, floor) = floor_at(&t, x, z, 0.112).expect("a floor");
        assert_eq!((y, floor), (0.121, Floor::Top(band(0.121))));
        let again = floor_at(&t, x, z, y).expect("a floor").1;
        assert_ne!(again, floor, "asked by its height, the floor is another");
        // The map made of it is walked with no fault all the same.
        let (routes, _, _) = check(&t);
        assert!(routes.at_floor(0, 0, floor).is_some());
    }

    /// The walk asks the ground a making begins from (`unbegun`): a map with
    /// the plate east of a wall gone, or with no block at all, holds nothing
    /// that is wrong and lacks no step from a place it has, and is no map of
    /// the ground.
    #[test]
    fn ground_a_making_begins_from_and_the_map_lacks_is_told_of() {
        let (routes, _, t) = check(&plate(&[Prism::rect(-0.2, -17.0, 0.2, 17.0, 0.0, 3.0)]));
        let asked_of = |map: &Routes, seed: &(dyn Fn(f32, f32) -> bool + Sync)| {
            assert_eq!(map.check(), Ok(()));
            let n = map.block_count();
            assert_eq!(faults(map, &t, 0..n, 5).1, Vec::<String>::new());
            assert_eq!(laid_over(map, 5), Vec::<String>::new());
            assert_eq!(places(map, &t, 0..n, 5).1, Vec::<String>::new());
            assert_eq!(missing(map, &t, 0..n, 5).1, Vec::<String>::new());
            let mut points = 0;
            let mut found = Vec::new();
            for tile in plate_tiles(&t) {
                let (more, lines, _) = unbegun(map, &t, seed, tile, 5);
                points += more;
                found.extend(lines);
            }
            (points, found)
        };
        let asked = |map: &Routes| asked_of(map, &anywhere);
        // As made: every lattice point of the plate is asked, and none lacks.
        assert_eq!(plate_tiles(&t).len(), 4);
        assert_eq!(asked(&routes), (160 * 160, Vec::new()));
        // The east side gone (the tiles east of the wall).
        let half = without(&routes, &|b| b.tile.0 == 0);
        assert!(half.block_count() > 0 && half.block_count() < routes.block_count());
        let (_, found) = asked(&half);
        assert!(
            found
                .iter()
                .any(|line| line.contains("the map has no place at")),
            "{found:?}"
        );
        // No block at all.
        let (_, found) = asked(&Routes::from_parts(Vec::new(), Vec::new()));
        assert!(!found.is_empty());
        // Only the ground a making begins from is asked: of a making begun
        // west of the wall, the half map lacks nothing.
        let west = |x: f32, _: f32| x < 0.0;
        assert_eq!(asked_of(&half, &west), (80 * 160, Vec::new()));
    }

    /// A deck over the pond, shore to shore: its places are in the map though
    /// the ground under them is deep water that nobody walks, and it joins
    /// the shores. Held to the ground under them, the map had no pier, no
    /// bridge and no harbour light.
    #[test]
    fn a_deck_over_deep_water_is_walked() {
        let heights: Vec<f32> = (0..=16)
            .flat_map(|iz| {
                (0..=16).map(move |ix| {
                    let (x, z) = (-16.0 + 2.0 * ix as f32, -16.0 + 2.0 * iz as f32);
                    let from = ((x - 8.0f32).powi(2) + (z + 8.0f32).powi(2)).sqrt();
                    (from - 6.0).clamp(-4.0, 0.0)
                })
            })
            .collect();
        let lake = Waters::new(vec![Water {
            name: "the pond".into(),
            center: [8.0, -8.0],
            level: 0.0,
            radius: 8.0,
        }])
        .expect("a water");
        let deck = slab(-1.0, -9.0, 15.9, -7.0, -5.0, 0.2);
        let t = Terrain::from_heights(16, 2.0, [0.0; 3], -20.0, heights)
            .expect("a ground")
            .with_waters(Arc::new(lake))
            .with_obstacles(Arc::new(
                Obstacles::from_prisms(&[deck]).expect("a good prism"),
            ));
        let (routes, _, t) = check(&t);
        let (x, z) = point(40, -40);
        assert!(t.float_height(x, z).is_some(), "deep water under the deck");
        let middle = routes.locate(&t, at(x, 0.2, z)).expect("the deck's middle");
        assert!(routes.block(middle).is_some_and(|b| !b.ground));
        // Nobody stands on the bed under it.
        assert_eq!(routes.locate(&t, at(x, t.ground(x, z), z)), None);
        let west = routes
            .locate(&t, at(-8.0, 0.0, -8.0))
            .expect("the west shore");
        assert!(reach(&routes, west, &any_block).contains(&middle));
        assert!(reach(&routes, middle, &any_block).contains(&west));
    }

    /// The walk of a map (`faults`, `laid_over`) is what stands between a
    /// making that went wrong and a file: it finds a way out sent to another
    /// block, a block stretched over places nobody steps between, and two
    /// blocks that hold one place.
    #[test]
    fn the_walk_finds_what_is_wrong_with_a_map() {
        let (routes, _, t) = check(&plate(&[
            Prism::rect(-0.2, -17.0, 0.2, -0.8, 0.0, 3.0),
            Prism::rect(-0.2, 0.8, 0.2, 17.0, 0.0, 3.0),
        ]));
        let n = routes.block_count();
        let blocks = routes.blocks().to_vec();
        let ways: Vec<Vec<Way>> = (0..n as u32).map(|i| routes.ways_out(i).to_vec()).collect();
        let found = |blocks: &[Block], ways: &[Vec<Way>]| {
            let map = Routes::from_parts(blocks.to_vec(), ways.to_vec());
            (
                faults(&map, &t, 0..map.block_count(), 5).1,
                laid_over(&map, 5),
            )
        };
        assert_eq!(found(&blocks, &ways), (Vec::new(), Vec::new()));
        // A way out that names a block two on from the one it leads into.
        let from = (0..n).find(|i| !ways[*i].is_empty()).expect("a way out");
        let mut sent = ways.clone();
        sent[from][0].to = (sent[from][0].to + 2) % n as u32;
        let (walked, _) = found(&blocks, &sent);
        assert!(
            walked
                .iter()
                .any(|line| line.contains("ends in another block")),
            "{walked:?}"
        );
        // A way out from a place that takes no such step: against the wall.
        let west = routes
            .locate(&t, at(-8.0, 0.0, 8.0))
            .expect("west of the wall") as usize;
        let east_border = blocks[west].x1;
        let mut blind = ways.clone();
        blind[west].push(Way {
            to: sent[from][0].to,
            way: 0,
            from: (east_border, blocks[west].z1),
            len: 1,
        });
        let (walked, _) = found(&blocks, &blind);
        assert!(!walked.is_empty(), "a step into the wall is no way out");
        // A block stretched into the wall.
        let mut stretched = blocks.clone();
        stretched[west].x1 += 3;
        let (walked, over) = found(&stretched, &ways);
        assert!(
            walked
                .iter()
                .any(|line| line.contains("do not step to each other"))
                || !over.is_empty(),
            "{walked:?} {over:?}"
        );
        // The same block twice.
        let mut twice = blocks.clone();
        twice.insert(west + 1, blocks[west]);
        let mut twice_ways = ways.clone();
        twice_ways.insert(west + 1, Vec::new());
        assert!(!laid_over(&Routes::from_parts(twice, twice_ways), 5).is_empty());
        // And on a top: two blocks of one floor that hold one place.
        let top = Block {
            ground: false,
            band: 7,
            ..blocks[west]
        };
        let on_tops = |second: Block| {
            laid_over(
                &Routes::from_parts(vec![top, second], vec![Vec::new(), Vec::new()]),
                5,
            )
        };
        assert!(!on_tops(top).is_empty());
        assert!(
            on_tops(Block { band: 8, ..top }).is_empty(),
            "another floor"
        );

        // The walk of everything, which says whether a map is written,
        // asks both of these, of a window's map as of the whole plate's. A
        // window's is asked nothing else but its places, so there what is
        // told is theirs alone: the way out that names another block is the
        // walk of the steps', and a block laid over itself the other's.
        // (No test gave the walk of everything a map only these two find
        // fault with, and with either taken out of it every test passed:
        // the fifth read of 2026-12-29.)
        let window = Some((P2::new(1.0, 1.0), P2::new(15.0, 15.0)));
        let sent_map = Routes::from_parts(blocks.clone(), sent.clone());
        for window in [window, None] {
            let found = walk(&sent_map, &t, &anywhere, window, 3);
            assert!(found.faults > 0, "{found:#?}");
            if window.is_some() {
                assert!(
                    found
                        .shown
                        .iter()
                        .all(|line| line.contains("ends in another block")),
                    "{found:#?}"
                );
            }
        }
        let (ix, iz) = super::super::on(8.0, 8.0);
        let (tile, (lx, lz)) = tile_of(ix, iz);
        let one = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let alone = Routes::from_parts(vec![one], vec![Vec::new()]);
        assert_eq!(walk(&alone, &t, &anywhere, window, 3).faults, 0);
        let doubled = Routes::from_parts(vec![one, one], vec![Vec::new(), Vec::new()]);
        let found = walk(&doubled, &t, &anywhere, window, 3);
        assert_eq!(found.faults, 1, "{found:#?}");
        assert!(found.shown[0].contains("both hold"), "{found:#?}");
        assert!(walk(&doubled, &t, &anywhere, None, 3).faults > 0);

        // What the map lacks (`missing`). Nothing, as made.
        let lacking = |blocks: &[Block], ways: &[Vec<Way>]| {
            let map = Routes::from_parts(blocks.to_vec(), ways.to_vec());
            lacks(&map, &t, &anywhere)
        };
        assert_eq!(lacking(&blocks, &ways), Vec::<String>::new());
        // A way out dropped: the steps it carried are the feet's still.
        let straight = (0..n)
            .find(|i| ways[*i].iter().any(Way::straight))
            .expect("a straight way out");
        let mut dropped = ways.clone();
        dropped[straight].retain(|way| !way.straight());
        let found = lacking(&blocks, &dropped);
        assert!(
            found.iter().any(|line| line.contains("is no way out into")),
            "{found:?}"
        );
        // A way out cut short by a step.
        let long = (0..n)
            .find(|i| ways[*i].iter().any(|way| way.len > 2))
            .expect("a way out of some steps");
        let mut shorter = ways.clone();
        for way in &mut shorter[long] {
            if way.len > 2 {
                way.len -= 1;
            }
        }
        let found = lacking(&blocks, &shorter);
        assert!(
            found.iter().any(|line| line.contains("is no way out into")),
            "{found:?}"
        );
        // A block a row short: the feet step from it to places the map lacks.
        let mut narrow = blocks.clone();
        narrow[west].z1 -= 1;
        let found = lacking(&narrow, &ways);
        assert!(
            found
                .iter()
                .any(|line| line.contains("comes to a place the map lacks")),
            "{found:?}"
        );

        // A corner way dropped: of four tiles of open plate, each joined to
        // the one across the corner by one corner step.
        let (open_routes, _, open) = check(&plate(&[]));
        let (blocks, mut ways) = parts(&open_routes);
        assert!(ways[0].iter().any(|way| !way.straight()));
        ways[0].retain(Way::straight);
        let found = lacks(&Routes::from_parts(blocks, ways), &open, &anywhere);
        assert!(
            found.iter().any(|line| line.contains("is no way out into")),
            "{found:?}"
        );
    }

    /// Every step of a way out is walked, not its ends alone. Two columns of
    /// places side by side with a post between them half way along: the way
    /// out from one to the other is good at both ends (`Routes::check` asks
    /// no more), and the feet do not take its middle steps.
    #[test]
    fn every_step_of_a_way_out_is_walked() {
        // Between the lattice columns x = 3.87 and x = 4.07, at z = 3.03.
        let t = plate(&[Prism::rect(3.92, 2.98, 4.02, 3.08, 0.0, 3.0)]);
        let column = |x: u16| Block {
            tile: (0, 0),
            x0: x,
            z0: 10,
            x1: x,
            z1: 19,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let across = Way {
            to: 1,
            way: 0,
            from: (19, 10),
            len: 10,
        };
        let map = Routes::from_parts(vec![column(19), column(20)], vec![vec![across], Vec::new()]);
        assert_eq!(map.check(), Ok(()));
        let (_, found) = faults(&map, &t, 0..2, 200);
        let refused: Vec<u32> = found
            .iter()
            .filter(|line| line.contains("is not taken"))
            .filter_map(|line| {
                let rest = line.split("step ").nth(1)?;
                rest.split(' ').next()?.parse().ok()
            })
            .collect();
        assert_eq!(refused, [3, 4, 5, 6, 7], "{found:#?}");
    }

    /// A tear in the ground: west of a seam between two columns of the
    /// lattice the ground rises one in one toward the north from the plate's
    /// middle, and east of it the ground is level. South of the middle a
    /// row of places steps across the seam both ways; a pace north of it the
    /// west side is too far over the east for the step up, and the row is
    /// two. Up and down each side of the seam every step is taken both ways.
    /// A block is cut where its row stops stepping along itself, not only
    /// where it stops stepping from the row before: laid across the tear it
    /// holds places that do not step to each other.
    #[test]
    fn a_block_is_cut_where_its_rows_stop_stepping_along_themselves() {
        let heights: Vec<f32> = (0..=40)
            .flat_map(|iz| {
                (0..=40).map(move |ix| {
                    let z = -2.0 + 0.1 * iz as f32;
                    if ix <= 21 {
                        z.max(0.0)
                    } else {
                        0.0
                    }
                })
            })
            .collect();
        let t = Terrain::from_heights(40, 0.1, [0.0; 3], -5.0, heights).expect("a ground");
        // South of the middle the two sides step to each other; in the
        // north the west side is a metre and more over the east.
        let across = |iz: i32| {
            let (west, east) = (point(0, iz), point(1, iz));
            let (w, e) = (
                at(west.0, t.ground(west.0, west.1), west.1),
                at(east.0, t.ground(east.0, east.1), east.1),
            );
            (
                feet_step(&t, w, Vec3f { y: w.y, ..e }).is_some(),
                feet_step(&t, e, Vec3f { y: e.y, ..w }).is_some(),
            )
        };
        assert_eq!(across(-5), (true, true));
        assert_eq!(across(8), (true, false), "down the tear, and not up it");
        // And north along either side of it, both ways.
        for ix in [0, 1] {
            let (south, north) = (point(ix, 7), point(ix, 8));
            let (s, n) = (
                at(south.0, t.ground(south.0, south.1), south.1),
                at(north.0, t.ground(north.0, north.1), north.1),
            );
            assert!(feet_step(&t, s, Vec3f { y: s.y, ..n }).is_some());
            assert!(feet_step(&t, n, Vec3f { y: n.y, ..s }).is_some());
        }
        // (A corner step does lead back up the tear, where the straight one
        // does not: its run is longer for the same rise. The feet take it,
        // so the map has it.)
        let (routes, _, t) = check(&t);
        let (west, east) = (point(0, 8), point(1, 8));
        assert_ne!(
            routes.locate(&t, at(west.0, t.ground(west.0, west.1), west.1)),
            routes.locate(&t, at(east.0, 0.0, east.1)),
            "two blocks across the tear"
        );
    }

    /// The ways out a list of steps comes to (`ways_of`), by itself: a run
    /// is steps side by side, from one block into one other, by one way,
    /// along one line; and of the corner steps between two blocks the first
    /// is kept, where no straight way joins them.
    #[test]
    fn steps_side_by_side_are_one_way_out_and_others_are_not() {
        let way = |to: u32, way: u8, from: (u16, u16), len: u16| Way { to, way, from, len };
        let of = |steps: &[Step]| {
            let mut out = ways_of(steps.to_vec());
            out.sort_unstable();
            out
        };
        // Three steps east side by side, in any order and one of them twice.
        assert_eq!(
            of(&[
                (0, 1, 0, (5, 2)),
                (0, 1, 0, (5, 0)),
                (0, 1, 0, (5, 1)),
                (0, 1, 0, (5, 1)),
            ]),
            vec![(0, way(1, 0, (5, 0), 3))]
        );
        // A gap in them: two ways out.
        assert_eq!(
            of(&[(0, 1, 0, (5, 0)), (0, 1, 0, (5, 1)), (0, 1, 0, (5, 3))]),
            vec![(0, way(1, 0, (5, 0), 2)), (0, way(1, 0, (5, 3), 1))]
        );
        // Side by side into two blocks: a way out into each.
        assert_eq!(
            of(&[(0, 1, 0, (5, 0)), (0, 2, 0, (5, 1))]),
            vec![(0, way(1, 0, (5, 0), 1)), (0, way(2, 0, (5, 1), 1))]
        );
        // Out of two blocks, by two ways, and along two lines.
        assert_eq!(
            of(&[(0, 2, 0, (5, 0)), (1, 2, 0, (5, 1))]),
            vec![(0, way(2, 0, (5, 0), 1)), (1, way(2, 0, (5, 1), 1))]
        );
        assert_eq!(
            of(&[(0, 1, 0, (5, 0)), (0, 1, 1, (5, 1))]),
            vec![(0, way(1, 0, (5, 0), 1)), (0, way(1, 1, (5, 1), 1))]
        );
        assert_eq!(
            of(&[(0, 1, 0, (5, 0)), (0, 1, 0, (6, 1))]),
            vec![(0, way(1, 0, (5, 0), 1)), (0, way(1, 0, (6, 1), 1))]
        );
        // Along z the run is along x.
        assert_eq!(
            of(&[(0, 1, 2, (3, 9)), (0, 1, 2, (4, 9)), (0, 1, 2, (5, 9))]),
            vec![(0, way(1, 2, (3, 9), 3))]
        );
        assert_eq!(
            of(&[(0, 1, 3, (3, 9)), (0, 1, 3, (3, 10))]),
            vec![(0, way(1, 3, (3, 9), 1)), (0, way(1, 3, (3, 10), 1))]
        );
        // Corner steps: the first of them between two blocks, and none
        // beside a straight way; each way round is its own.
        assert_eq!(
            of(&[(0, 1, 4, (5, 5)), (0, 1, 6, (2, 5)), (1, 0, 7, (6, 6))]),
            vec![(0, way(1, 4, (5, 5), 1)), (1, way(0, 7, (6, 6), 1))]
        );
        assert_eq!(
            of(&[(0, 1, 4, (5, 5)), (0, 1, 0, (5, 4)), (0, 2, 5, (5, 0))]),
            vec![(0, way(1, 0, (5, 4), 1)), (0, way(2, 5, (5, 0), 1))]
        );
    }

    /// A bank half a metre high and a tenth of a metre across, between two
    /// rows of the lattice: the feet step down it and not back up. It runs
    /// across x or across z, with the high ground on the side of the first
    /// rows (`high_first`) or of the rest.
    fn bank(along_x: bool, high_first: bool) -> Terrain {
        let heights: Vec<f32> = (0..=40)
            .flat_map(|iz| {
                (0..=40).map(move |ix| {
                    let across = if along_x { ix } else { iz };
                    if (across <= 21) == high_first {
                        0.5
                    } else {
                        0.0
                    }
                })
            })
            .collect();
        Terrain::from_heights(40, 0.1, [0.0; 3], -5.0, heights).expect("a ground")
    }

    /// Inside a block every place steps to the next and back, along x and
    /// along z: a block laid over a bank the feet go down and not up is found
    /// by the one step of the two that is not taken, whichever way the bank
    /// runs and whichever side of it is high.
    #[test]
    fn the_walk_asks_the_step_forth_and_back_along_x_and_along_z() {
        for (along_x, high_first) in [(true, true), (false, true), (true, false), (false, false)] {
            let t = bank(along_x, high_first);
            let (first, second) = if along_x {
                (point(0, 2), point(1, 2))
            } else {
                (point(2, 0), point(2, 1))
            };
            let (first, second) = (at(first.0, 0.5, first.1), at(second.0, 0.0, second.1));
            let (high, low) = if high_first {
                (first, second)
            } else {
                (Vec3f { y: 0.5, ..second }, Vec3f { y: 0.0, ..first })
            };
            assert!((t.ground(high.x, high.z) - 0.5).abs() < 1e-6);
            assert!(t.ground(low.x, low.z).abs() < 1e-6);
            // Down it, and not up.
            let down = feet_step(&t, high, Vec3f { y: high.y, ..low }).expect("a step down");
            assert!(down.y.abs() < 1e-3, "{down:?}");
            assert!(feet_step(&t, low, Vec3f { y: low.y, ..high }).is_none());
            // As made, they are two blocks and one way out, and nothing is
            // wrong with it.
            let (routes, stats, _) = check(&t);
            assert!(stats.one_way > 0);
            assert_ne!(routes.locate(&t, high), routes.locate(&t, low));
            // One block laid over both rows.
            let over = Block {
                tile: (0, 0),
                x0: 0,
                z0: 0,
                x1: if along_x { 1 } else { 5 },
                z1: if along_x { 5 } else { 1 },
                ground: true,
                band: 0,
                doors: [NO_DOOR; 2],
            };
            let map = Routes::from_parts(vec![over], vec![Vec::new()]);
            assert_eq!(map.check(), Ok(()));
            let (_, found) = faults(&map, &t, 0..1, 20);
            assert!(
                !found.is_empty()
                    && found
                        .iter()
                        .all(|line| line.contains("do not step to each other")),
                "along x {along_x}, high first {high_first}: {found:?}"
            );
            // The same block on the high ground alone, or the low: sound.
            let one_side = Block {
                x1: if along_x { 0 } else { 5 },
                z1: if along_x { 5 } else { 0 },
                ..over
            };
            let map = Routes::from_parts(vec![one_side], vec![Vec::new()]);
            assert_eq!(faults(&map, &t, 0..1, 20).1, Vec::<String>::new());
        }
    }

    /// A map that says one tile holds floor upon floor, each over all of it,
    /// is told so at once and not gone through point by point.
    #[test]
    fn a_tile_that_claims_more_floors_than_any_ground_has_is_told_of() {
        let floors = |n: i16| {
            let blocks: Vec<Block> = (1..=n)
                .map(|of| Block {
                    tile: (0, 0),
                    x0: 0,
                    z0: 0,
                    x1: TILE as u16 - 1,
                    z1: TILE as u16 - 1,
                    ground: false,
                    band: of,
                    doors: [NO_DOOR; 2],
                })
                .collect();
            let ways = vec![Vec::new(); blocks.len()];
            let map = Routes::from_parts(blocks, ways);
            assert_eq!(map.check(), Ok(()));
            laid_over(&map, 5)
        };
        assert_eq!(floors(2), Vec::<String>::new());
        let found = floors(4_000);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("more than any ground has"), "{found:?}");
    }

    #[test]
    fn a_window_keeps_the_map_to_its_tiles() {
        let t = plate(&[]);
        let window = Some((P2::new(1.0, 1.0), P2::new(10.0, 10.0)));
        let (routes, stats) = make(&t, &anywhere, window, 1, &quiet);
        assert_eq!((stats.tiles, routes.block_count()), (1, 1));
        assert_eq!((routes.way_count(), stats.lost_exits), (0, 0));
        assert!(routes.locate(&t, at(8.0, 0.0, 8.0)).is_some());
        assert_eq!(routes.locate(&t, at(-8.0, 0.0, 8.0)), None);
        // A window is kept to the plate: one that reaches far past it is the
        // whole plate's, and no more tiles than the plate has are asked for.
        let far = Some((P2::new(-1e9, -1e9), P2::new(1e30, 1e30)));
        let (wide, stats) = make(&t, &anywhere, far, 2, &quiet);
        assert_eq!((stats.tiles, stats.floods), (4, 4));
        assert_eq!(wide, make(&t, &anywhere, None, 2, &quiet).0);
        // A window that does not meet the plate touches no tile of it, and
        // neither does one whose corners are no numbers.
        for off in [
            (P2::new(100.0, 100.0), P2::new(120.0, 120.0)),
            (P2::new(-1e9, 20.0), P2::new(1e9, 30.0)),
            (P2::new(f32::NAN, 0.0), P2::new(1.0, 1.0)),
        ] {
            let (none, stats) = make(&t, &anywhere, Some(off), 2, &quiet);
            assert_eq!((none.block_count(), stats.floods), (0, 0), "{off:?}");
        }
        // And a probe of a spot off the plate says so: far off it, and at its
        // very edge, where the lattice point nearest the spot lies past it.
        assert_eq!(probe(&t, 1e30, 0.0).len(), 1);
        assert_eq!(probe(&t, 15.99, 0.0).len(), 1);
        // The spot itself is asked, before its lattice point: one just past
        // the plate's edge whose nearest lattice point lies on the plate is
        // off it, and so is one that is no number (whose "nearest" lattice
        // point is the plate's middle).
        assert_eq!(probe(&t, -16.02, 0.0).len(), 1);
        assert_eq!(probe(&t, f32::NAN, 0.0).len(), 1);
        assert_eq!(probe(&t, 0.0, f32::INFINITY).len(), 1);
        assert!(probe(&t, 8.0, 8.0).len() > 8);
        // At the last lattice point on the plate, the steps past its edge
        // are not asked.
        let at_the_edge = probe(&t, 15.9, 0.0);
        assert!(at_the_edge
            .iter()
            .any(|line| line.contains("off the plate")));
        assert!(at_the_edge.len() > 8);
    }

    #[test]
    fn only_ground_an_animal_may_be_put_on_is_begun_from() {
        // Nothing is seeded: nothing is flooded.
        let t = plate(&[]);
        let (routes, stats) = make(&t, &|_, _| false, None, 2, &quiet);
        assert_eq!((routes.block_count(), stats.places), (0, 0));
        // Begun west of a wall only: through a gap in the wall the flood
        // comes to the east side, and the map is the map of the plate begun
        // everywhere; with no gap the east side is not in it.
        let west_only = |x: f32, _: f32| x < -2.0;
        let gap = plate(&[
            Prism::rect(-0.2, -17.0, 0.2, -0.8, 0.0, 3.0),
            Prism::rect(-0.2, 0.8, 0.2, 17.0, 0.0, 3.0),
        ]);
        let (routes, stats) = make(&gap, &west_only, None, 2, &quiet);
        assert!(routes.locate(&gap, at(8.0, 0.0, 8.0)).is_some());
        let (everywhere, all) = make(&gap, &anywhere, None, 2, &quiet);
        assert_eq!(stats.places, all.places);
        assert_eq!(routes, everywhere);
        let shut = plate(&[Prism::rect(-0.2, -17.0, 0.2, 17.0, 0.0, 3.0)]);
        let (routes, _) = make(&shut, &west_only, None, 2, &quiet);
        assert!(routes.locate(&shut, at(-8.0, 0.0, 8.0)).is_some());
        assert_eq!(routes.locate(&shut, at(8.0, 0.0, 8.0)), None, "no gap");
        sound(&routes, &shut);
        assert_eq!(lacks(&routes, &shut, &west_only), Vec::<String>::new());
        // Begun on both sides, both are in the map: places of their own,
        // which no way leads to from the other side.
        let (routes, _) = make(&shut, &anywhere, None, 2, &quiet);
        let west = routes.locate(&shut, at(-8.0, 0.0, 8.0)).expect("west");
        let east = routes.locate(&shut, at(8.0, 0.0, 8.0)).expect("east");
        assert!(!reach(&routes, west, &any_block).contains(&east));
    }
    /// The points of faces a walk has gone down are kept tile by tile
    /// (`GoneDown`): the same spot of two tiles is two points. (Kept as one,
    /// a face gone down in one tile was gone down in every other at the
    /// same spot of it, and the walk passed it by. No test plate was wide
    /// enough for two tiles to have a face at one spot of each; the fourth
    /// read of 2026-12-29.)
    #[test]
    fn a_point_of_a_face_is_gone_down_once_in_its_own_tile() {
        let mut gone = GoneDown::default();
        assert!(gone.take(5, 5), "new");
        assert!(!gone.take(5, 5), "gone down already");
        // The same spot of the tile beside it, of the one below it, and of
        // the one across the corner the other way.
        assert!(gone.take(5 + TILE, 5));
        assert!(gone.take(5, 5 + TILE));
        assert!(gone.take(5 - TILE, 5 - TILE));
        assert!(!gone.take(5 + TILE, 5) && !gone.take(5 - TILE, 5 - TILE));
        // Its neighbours in its own tile are other points.
        assert!(gone.take(6, 5) && gone.take(5, 6));
        assert_eq!(gone.tiles.len(), 4);
        // A point whose tile has no number is never gone down, and nothing
        // is kept for it.
        assert!(!gone.take(i32::MAX, 5) && !gone.take(5, i32::MIN));
        assert!(!gone.take(i32::MAX, 5));
        assert_eq!(gone.tiles.len(), 4);
    }

    /// A ring of ground round a pillar on the corner where four tiles meet,
    /// walled in, with a wall across it a pace east of the tile line on its
    /// north side. Begun in the north-west tile only, the flood goes round
    /// both ways: one step east into the pocket before that wall, and the
    /// long way round by the west, the south and the east to the wall's
    /// other side. So the north-east tile is flooded in the second round
    /// from the pocket, and again in the fourth from the south: flooded
    /// again, a tile begins from everything it was ever handed, and not
    /// only from what the last round brought. (A tile is flooded from
    /// nothing each time. No test had a tile handed two things in two
    /// rounds; the fourth read of 2026-12-29.)
    #[test]
    fn a_tile_flooded_again_begins_from_all_it_was_ever_handed() {
        let wall = |x0: f32, z0: f32, x1: f32, z1: f32| Prism::rect(x0, z0, x1, z1, 0.0, 3.0);
        let t = plate(&[
            wall(-2.0, -2.0, 2.0, 2.0),
            wall(-6.4, -6.4, 6.4, -6.0),
            wall(-6.4, 6.0, 6.4, 6.4),
            wall(-6.4, -6.4, -6.0, 6.4),
            wall(6.0, -6.4, 6.4, 6.4),
            wall(0.8, -6.2, 1.2, -1.8),
        ]);
        let corner = |x: f32, z: f32| (-5.5..-3.0).contains(&x) && (-5.5..-3.0).contains(&z);
        let (routes, stats) = make(&t, &corner, None, 4, &quiet);
        assert_eq!((stats.rounds, stats.lost_exits), (4, 0));
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &corner), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &corner));
        let home = routes
            .locate(&t, at(-4.0, 0.0, -4.0))
            .expect("where it began");
        // The pocket: the two lattice columns between the tile line and the
        // wall.
        let (px, pz) = point(1, -20);
        assert!((0.2..0.4).contains(&px), "{px}");
        assert_ne!(tile_of(1, -20).0, tile_of(-1, -20).0);
        let pocket = routes.locate(&t, at(px, 0.0, pz)).expect("the pocket");
        let beyond = routes
            .locate(&t, at(4.0, 0.0, -4.0))
            .expect("beyond the wall");
        assert_eq!(
            routes.block(pocket).map(|b| b.tile),
            routes.block(beyond).map(|b| b.tile),
            "one tile holds both"
        );
        let from_home = reach(&routes, home, &any_block);
        assert!(from_home.contains(&pocket) && from_home.contains(&beyond));
        // Nothing outside the ring: no making began there.
        assert_eq!(routes.locate(&t, at(-10.0, 0.0, -10.0)), None);
        // The steps asked are every flood's: eight of each place (the ring
        // is nowhere near the plate's edge), and the pocket's twice, once in
        // each flood of its tile that had it. (Only each tile's last flood
        // was counted; the fourth read of 2026-12-29.)
        let in_the_pocket = (0..=1)
            .flat_map(|ix| (-40..0).map(move |iz| (ix, iz)))
            .filter(|(ix, iz)| routes.at_floor(*ix, *iz, Floor::Ground).is_some())
            .count() as u64;
        assert!(in_the_pocket > 20, "{in_the_pocket}");
        assert_eq!(stats.steps_asked, 8 * (stats.places + in_the_pocket));
    }

    /// The cliff, with a wall across the low ground: the ground west of the
    /// wall, the ground between the wall and the cliff's foot, and the
    /// plateau. A map of all three (begun everywhere) is asked as the map of
    /// a making begun west of the wall only. No walk from there comes to the
    /// plateau, so the face the plateau steps onto is not gone down, and the
    /// ground at its foot is not come to either: both are told of, and no
    /// step is asked of a face. (`unreached` goes down a face only from a
    /// block it has come to. Going down every face that any block steps
    /// onto, it came to the foot by way of a plateau it never came to, and
    /// said nothing of the foot. Nothing held this; the fourth read of
    /// 2026-12-29.)
    #[test]
    fn the_walk_goes_down_a_face_only_from_a_block_it_has_come_to() {
        let walled = cliff().with_obstacles(Arc::new(
            Obstacles::from_prisms(&[Prism::rect(-10.2, -17.0, -9.8, 17.0, 0.0, 3.0)])
                .expect("a good prism"),
        ));
        let (routes, _, t) = check(&walled);
        let far = routes
            .locate(&t, at(-13.0, 0.0, 1.0))
            .expect("west of the wall");
        let foot = routes
            .locate(&t, at(-7.0, 0.0, 1.0))
            .expect("at the cliff's foot");
        let top = routes.locate(&t, at(8.0, 10.0, 1.0)).expect("the plateau");
        assert!(!reach(&routes, far, &any_block).contains(&foot));
        let n = routes.block_count();
        let (_, lacking, entered) = missing(&routes, &t, 0..n, 5);
        assert!(lacking.is_empty() && !entered.is_empty());
        let west = |x: f32, _: f32| x < -12.0;
        let mut begun = Vec::new();
        for tile in plate_tiles(&t) {
            begun.extend(unbegun(&routes, &t, &west, tile, 5).2);
        }
        assert!(begun.contains(&far) && !begun.contains(&foot) && !begun.contains(&top));
        let (asked, found) = unreached(&routes, &t, &begun, &entered, 1_000);
        assert_eq!(asked, 0, "no face is gone down");
        let told = |block: u32| {
            found
                .iter()
                .any(|line| line.starts_with(&format!("block {block} ")))
        };
        assert!(told(foot) && told(top) && !told(far), "{found:?}");
        // Every block east of the wall, and none west of it.
        let east_of_it = routes
            .blocks()
            .iter()
            .filter(|b| routes.place_at(&t, b, b.x0, b.z0).x > -10.0)
            .count();
        assert_eq!(found.len(), east_of_it, "{found:?}");
        assert!(found
            .iter()
            .all(|line| line.contains("no walk comes to it")));
    }

    /// A cliff in two drops with a ledge between: plateau, face, ledge,
    /// face, low ground.
    fn terraced() -> Terrain {
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| [20.0, 20.0, 20.0, 10.0, 10.0, 0.0, 0.0, 0.0, 0.0])
            .collect();
        Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground")
    }

    /// Down a cliff in two drops. From the plateau the feet go down the
    /// first face onto the ledge, walk the ledge, and go on down the second
    /// face to the low ground. Begun on the plateau only, the map holds the
    /// ledge and the low ground, and no way out joins the three levels. A
    /// map without the low ground is told of from the ledge: a block the
    /// walk came to down one face, whose own places step onto the next.
    /// (Every ground with a face had one face and level ground below it:
    /// the chain was run by no test. The fourth read of 2026-12-29.)
    #[test]
    fn a_ledge_part_of_the_way_down_is_come_to_and_gone_on_down_from() {
        let t = terraced();
        let above = |x: f32, _: f32| x < -10.0;
        let (routes, stats) = make(&t, &above, None, 4, &quiet);
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &above), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &above));
        // Both faces: twenty lattice columns each, the plate's whole length.
        assert_eq!(stats.descended, 2 * 20 * 160);
        let top = routes
            .locate(&t, at(-12.0, 20.0, 1.0))
            .expect("the plateau");
        let ledge = routes.locate(&t, at(-2.0, 10.0, 1.0)).expect("the ledge");
        let low = routes
            .locate(&t, at(8.0, 0.0, 1.0))
            .expect("the low ground");
        assert_eq!(stats.one_way, 0);
        assert!(!reach(&routes, top, &any_block).contains(&ledge));
        assert!(!reach(&routes, ledge, &any_block).contains(&low));
        // Without the low ground: the east tiles hold nothing else.
        assert!(routes.block(low).is_some_and(|b| b.tile.0 == 0));
        assert!(routes.block(ledge).is_some_and(|b| b.tile.0 == -1));
        let cut = without(&routes, &|b| b.tile.0 == 0);
        sound(&cut, &t);
        let found = lacks(&cut, &t, &above);
        assert!(!found.is_empty(), "the low ground is lacking");
        assert!(
            found
                .iter()
                .all(|line| line.contains("the feet come to a place the map lacks")),
            "{found:?}"
        );
        // And without the ledge too, it is the ledge that is lacking.
        let cut = without(&routes, &|b| {
            b.tile.0 == 0 || routes.place_at(&t, b, b.x0, b.z0).y < 15.0
        });
        assert!(cut.block_count() > 0);
        let found = lacks(&cut, &t, &above);
        assert!(
            !found.is_empty() && found.iter().all(|line| line.contains(", 10.00, ")),
            "{found:?}"
        );

        // A slab over the foot of the first face, a metre over the ledge:
        // too high to step onto from the ledge, and the walk down the face
        // comes down onto it. Its top is a floor a body stands on, over
        // ground that is a face: places, and no points of the face.
        let slabbed = terraced().with_obstacles(Arc::new(
            Obstacles::from_prisms(&[slab(-4.6, -1.0, -3.0, 1.0, 9.0, 11.0)])
                .expect("a good prism"),
        ));
        let (routes, stats) = make(&slabbed, &above, None, 4, &quiet);
        sound(&routes, &slabbed);
        assert_eq!(lacks(&routes, &slabbed, &above), Vec::<String>::new());
        agrees(&routes, &stats, &slabbed, &whole(&slabbed, &above));
        let (ix, iz) = super::super::on(-4.33, 0.03);
        let (x, z) = point(ix, iz);
        assert!(is_face(&slabbed, x, z) && slabbed.ground(x, z) < 11.0);
        let on_it = routes
            .at_floor(ix, iz, Floor::Top(band(11.0)))
            .expect("on the slab, over the face");
        // Nothing leads up onto it from the ledge.
        let ledge = routes
            .locate(&slabbed, at(-2.0, 10.0, 3.0))
            .expect("the ledge");
        assert!(!reach(&routes, ledge, &any_block).contains(&on_it));
    }

    /// A room closed on all four sides, wholly under a deck that is walked
    /// (a stair leads up to it from outside). The room's floor is ground a
    /// making begins from like any other: a point is passed over where the
    /// flood has a place on the GROUND there already, and not where it has
    /// one on the deck over it. (Passed over for any place at the point,
    /// the room was left out, and no test said so; the fourth read of
    /// 2026-12-29.)
    #[test]
    fn ground_under_a_walked_deck_is_begun_from_all_the_same() {
        let mut prisms: Vec<Prism> = (0..6)
            .map(|k| {
                let x = -8.6 + 0.6 * k as f32;
                slab(x, -1.0, x + 0.6, 1.0, 0.0, 0.4 * (k + 1) as f32)
            })
            .collect();
        prisms.push(slab(-5.0, -3.0, 6.0, 3.0, 2.2, 2.4));
        // Its walls stand up to the deck's underside, and are floors under
        // it (a solid that is no floor is a wall to whoever walks over it).
        prisms.extend([
            slab(0.0, -2.0, 4.0, -1.8, 0.0, 2.2),
            slab(0.0, 1.8, 4.0, 2.0, 0.0, 2.2),
            slab(0.0, -2.0, 0.2, 2.0, 0.0, 2.2),
            slab(3.8, -2.0, 4.0, 2.0, 0.0, 2.2),
        ]);
        let (routes, _, t) = check(&plate(&prisms));
        let (ix, iz) = super::super::on(2.0, 0.5);
        let (x, z) = point(ix, iz);
        let room = routes
            .at_floor(ix, iz, Floor::Ground)
            .expect("the room's floor");
        let over_it = routes
            .at_floor(ix, iz, Floor::Top(band(2.4)))
            .expect("the deck over it");
        assert_eq!(routes.locate(&t, at(x, 0.0, z)), Some(room));
        let outside = routes.locate(&t, at(-12.0, 0.0, 0.5)).expect("outside");
        let from_outside = reach(&routes, outside, &any_block);
        assert!(from_outside.contains(&over_it), "the deck is walked");
        assert!(!from_outside.contains(&room), "the room is closed");
        assert!(!reach(&routes, room, &any_block).contains(&outside));
    }

    /// A making begins on the floor a body put on the ground comes to rest
    /// on: the ground, a slab a step over it, or the top of a pile of such
    /// slabs, and never part of the way up one.
    #[test]
    fn a_making_begins_where_a_body_put_down_comes_to_rest() {
        let wall = |x0: f32, z0: f32, x1: f32, z1: f32| Prism::rect(x0, z0, x1, z1, 0.0, 3.0);
        let room = [
            wall(2.0, 2.0, 8.0, 2.2),
            wall(2.0, 7.8, 8.0, 8.0),
            wall(2.0, 2.0, 2.2, 8.0),
            wall(7.8, 2.0, 8.0, 8.0),
        ];
        // A room with no door, floored wall to wall by a slab a hand high:
        // no step from outside comes in, and the floor is in the map because
        // a making begins on it. (Nothing held that it does: every low slab
        // in a test was stepped onto from the ground beside it. The fourth
        // read of 2026-12-29.)
        let mut prisms = room.to_vec();
        prisms.push(slab(2.1, 2.1, 7.9, 7.9, 0.0, 0.16));
        let (routes, _, t) = check(&plate(&prisms));
        let (ix, iz) = super::super::on(5.0, 5.0);
        let floor = routes
            .at_floor(ix, iz, Floor::Top(band(0.16)))
            .expect("the room's floor");
        assert_eq!(routes.at_floor(ix, iz, Floor::Ground), None);
        let outside = routes.locate(&t, at(-8.0, 0.0, -8.0)).expect("outside");
        assert!(!reach(&routes, outside, &any_block).contains(&floor));

        // The same room with three tiers in it, each a step over the last
        // and smaller. Every lattice point of the room has one place, on the
        // highest tier that holds it. (Begun on the footing of the ground
        // and lifted once more, a place was begun on the second tier inside
        // the third, where a body's feet are on the third: and it was a
        // place to every walk.)
        let mut prisms = room.to_vec();
        prisms.extend([
            slab(2.1, 2.1, 7.9, 7.9, 0.0, 0.4),
            slab(3.5, 3.5, 6.5, 6.5, 0.0, 0.8),
            slab(4.5, 4.5, 5.5, 5.5, 0.0, 1.2),
        ]);
        let (routes, _, t) = check(&plate(&prisms));
        let (lo, hi) = (super::super::on(2.7, 2.7), super::super::on(7.3, 7.3));
        let mut on_each = [0usize; 3];
        for iz in lo.1..=hi.1 {
            for ix in lo.0..=hi.0 {
                let (x, z) = point(ix, iz);
                let rests_on = t
                    .obstacles()
                    .stand_top(P2::new(x, z), 2.0)
                    .expect("a tier holds it");
                for (k, tier) in [0.4f32, 0.8, 1.2].into_iter().enumerate() {
                    let has = routes.at_floor(ix, iz, Floor::Top(band(tier))).is_some();
                    assert_eq!(has, tier == rests_on, "({x}, {z}) on the tier at {tier}");
                    on_each[k] += usize::from(has);
                }
                assert_eq!(routes.at_floor(ix, iz, Floor::Ground), None);
            }
        }
        assert!(on_each.iter().all(|n| *n > 8), "{on_each:?}");
        // A pile of two slabs of one size, out in the open: a body put there
        // rests on top of it, 0.8 m up, and a making begins there. No step
        // leads up it or, clean, down off it: it is in the map, apart.
        let pile = [
            slab(-8.0, -8.0, -6.0, -6.0, 0.0, 0.4),
            slab(-8.0, -8.0, -6.0, -6.0, 0.0, 0.8),
        ];
        let (routes, _, t) = check(&plate(&pile));
        let (ix, iz) = super::super::on(-7.0, -7.0);
        let top = routes
            .at_floor(ix, iz, Floor::Top(band(0.8)))
            .expect("the top of the pile");
        assert_eq!(routes.at_floor(ix, iz, Floor::Top(band(0.4))), None);
        assert_eq!(routes.at_floor(ix, iz, Floor::Ground), None);
        let ground = routes.locate(&t, at(0.07, 0.0, 0.03)).expect("the ground");
        assert!(!reach(&routes, ground, &any_block).contains(&top));
        assert!(!reach(&routes, top, &any_block).contains(&ground));
        // And a pile of four: the body goes on up, a top at a time, until
        // nothing lifts it. (Climbing once, or twice, and lifted once more
        // by the floor's own rule, a making came to rest inside the pile,
        // which is no place, and the top had none: nothing here was high
        // enough to show it. The fifth read of 2026-12-29.)
        let pile: Vec<Prism> = (1..=4)
            .map(|k| slab(-8.0, -8.0, -6.0, -6.0, 0.0, 0.4 * k as f32))
            .collect();
        let (routes, _, t) = check(&plate(&pile));
        let (x, z) = point(ix, iz);
        assert_eq!(begun_at(&t, x, z).map(|p| p.0), Some(1.6));
        let top = routes
            .at_floor(ix, iz, Floor::Top(band(1.6)))
            .expect("the top of the pile of four");
        for under in [0.4f32, 0.8, 1.2] {
            assert_eq!(routes.at_floor(ix, iz, Floor::Top(band(under))), None);
        }
        assert_eq!(routes.at_floor(ix, iz, Floor::Ground), None);
        let ground = routes.locate(&t, at(0.07, 0.0, 0.03)).expect("the ground");
        assert!(!reach(&routes, ground, &any_block).contains(&top));
    }

    /// A block set on a tread where the next tread, a step up, holds the
    /// point too: a top of its band is there and a body has room, standing
    /// in the upper tread. A body there rests on the upper tread, no step
    /// comes to the lower one there, and the block is told of. (As the
    /// ground under a slab is, one storey up: only the walk of the whole
    /// plate, which no window's map is given, said anything of it. The
    /// fourth read of 2026-12-29.)
    #[test]
    fn a_tread_under_the_next_tread_is_no_place() {
        let treads = [
            slab(4.0, 4.0, 8.0, 6.0, 0.0, 0.2),
            slab(5.0, 4.0, 8.0, 6.0, 0.0, 0.5),
        ];
        let (routes, _, t) = check(&plate(&treads));
        let (ix, iz) = super::super::on(6.5, 5.0);
        let (x, z) = point(ix, iz);
        assert_eq!(t.support(x, z, 0.2, STEP_UP), 0.5);
        assert!(routes.at_floor(ix, iz, Floor::Top(band(0.5))).is_some());
        assert_eq!(routes.at_floor(ix, iz, Floor::Top(band(0.2))), None);
        let (tile, (lx, lz)) = tile_of(ix, iz);
        let under = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ground: false,
            band: band(0.2),
            doors: [NO_DOOR; 2],
        };
        let map = with_a_block(&routes, under);
        let n = map.block_count();
        assert_eq!(faults(&map, &t, 0..n, 5).1, Vec::<String>::new());
        assert_eq!(laid_over(&map, 5), Vec::<String>::new());
        let found = places(&map, &t, 0..n, 5).1;
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("under a top that a body there would be standing on"),
            "{found:?}"
        );
        // A window's map is walked for that, too.
        let window = Some((P2::new(1.0, 1.0), P2::new(15.0, 15.0)));
        assert_eq!(walk(&map, &t, &anywhere, window, 2).faults, 1);
    }

    /// A stair walled in on both sides, every tread's edge along a line of
    /// the lattice to the last digit of a float or a hair to either side of
    /// it, low treads and high ones, climbing east and climbing west. A step
    /// from one tread toward the next ends a hair off the lattice point, on
    /// the lower tread where the point itself is on the upper. However the
    /// hairs fall, the stair is climbed to its head and come down again.
    /// (The doorstep is one such edge, a hand over the ground. From a
    /// tread's height the rule was held by `floor_at`'s own tests alone, and
    /// no made map had such a stair; the fourth read of 2026-12-29.)
    #[test]
    fn a_stair_whose_treads_end_on_lattice_lines_is_climbed_and_come_down() {
        let mut steps_split_from_their_point = 0;
        for inward in [-1i32, 1] {
            for hair in [-1e-6f32, 0.0, 1e-6] {
                for rise in [0.16f32, 0.4] {
                    let way = inward as f32;
                    // Six treads three lattice steps deep; the sixth is the
                    // landing, and runs on three metres.
                    let edge = |k: i32| point(3 * k * inward, 0).0 + hair;
                    let end = edge(5) + 3.0 * way;
                    let between = |a: f32, b: f32, z0: f32, z1: f32, base: f32, top: f32| {
                        Prism::rect(a.min(b), z0, a.max(b), z1, base, top)
                    };
                    let mut prisms: Vec<Prism> = (0..6)
                        .map(|k| {
                            let to = if k == 5 { end } else { edge(k + 1) };
                            Prism {
                                flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
                                ..between(edge(k), to, -1.0, 1.0, 0.0, rise * (k + 1) as f32)
                            }
                        })
                        .collect();
                    prisms.extend([
                        between(edge(0), end + 0.4 * way, -1.4, -1.0, 0.0, 6.0),
                        between(edge(0), end + 0.4 * way, 1.0, 1.4, 0.0, 6.0),
                        between(end, end + 0.4 * way, -1.4, 1.4, 0.0, 6.0),
                    ]);
                    let t = plate(&prisms);
                    let what = format!("climbing {inward}, hair {hair}, rise {rise}");
                    let foot = edge(0);
                    let before = move |x: f32, _: f32| (x - foot) * way < -2.0;
                    let (routes, stats) = make(&t, &before, None, 4, &quiet);
                    sound(&routes, &t);
                    assert_eq!(lacks(&routes, &t, &before), Vec::<String>::new(), "{what}");
                    agrees(&routes, &stats, &t, &whole(&t, &before));
                    let street = routes
                        .locate(&t, at(foot - 4.0 * way, 0.0, 0.03))
                        .unwrap_or_else(|| panic!("{what}: the ground before it"));
                    let head = routes
                        .locate(&t, at(end - 1.0 * way, rise * 6.0, 0.03))
                        .unwrap_or_else(|| panic!("{what}: the landing"));
                    assert!(
                        reach(&routes, street, &any_block).contains(&head),
                        "{what}: up it"
                    );
                    assert!(
                        reach(&routes, head, &any_block).contains(&street),
                        "{what}: down it"
                    );
                    // The step straight up onto each tread's first lattice
                    // point, from the tread below: where it ends on the lower
                    // tread and the point itself is on the upper, the hair
                    // has come between them, which is the case this is for.
                    for k in 1..=5 {
                        let (lower, upper) = (rise * k as f32, rise * (k + 1) as f32);
                        let (x, z) = point(3 * k * inward, 0);
                        let on_the_upper = t.support(x, z, lower, STEP_UP) > lower + 0.01;
                        let (fx, _) = point(3 * k * inward - inward, 0);
                        let there = feet_step(&t, at(fx, lower, z), at(x, lower, z));
                        let split =
                            on_the_upper && there.is_some_and(|there| there.y < upper - 0.01);
                        steps_split_from_their_point += usize::from(split);
                    }
                }
            }
        }
        // And it did come up. (If the feet's sums ever change so that it
        // does not, this test holds nothing of the lift from a tread: the
        // fifth read of 2026-12-29.)
        assert!(
            steps_split_from_their_point > 0,
            "no step ended on a tread beside a point on the next"
        );
    }

    /// A jetty over deep water in two levels, a step between them whose
    /// edge lies along a line of the lattice, or a hair to either side of
    /// it. The feet go over the water on it from shore to its far end and
    /// back, step and all, however the hair falls. And said of one point: a
    /// lattice point a hair off the upper level's edge is a place on the
    /// upper level, over the water, as a step that ended on it says.
    /// (Whether it stood on a top was asked again of the point alone, which
    /// the upper level does not hold: over deep water that was no place,
    /// and a row of them cut the jetty at its step. The fourth read of
    /// 2026-12-29.)
    #[test]
    fn a_step_in_a_jetty_over_deep_water_is_gone_over_both_ways() {
        let heights: Vec<f32> = (0..=16)
            .flat_map(|iz| {
                (0..=16).map(move |ix| {
                    let (x, z) = (-16.0 + 2.0 * ix as f32, -16.0 + 2.0 * iz as f32);
                    let from = ((x - 8.0f32).powi(2) + (z + 8.0f32).powi(2)).sqrt();
                    (from - 6.0).clamp(-4.0, 0.0)
                })
            })
            .collect();
        let pond = |prisms: &[Prism]| {
            let lake = Waters::new(vec![Water {
                name: "the pond".into(),
                center: [8.0, -8.0],
                level: 0.0,
                radius: 8.0,
            }])
            .expect("a water");
            Terrain::from_heights(16, 2.0, [0.0; 3], -20.0, heights.clone())
                .expect("a ground")
                .with_waters(Arc::new(lake))
                .with_obstacles(Arc::new(
                    Obstacles::from_prisms(prisms).expect("good prisms"),
                ))
        };
        // The step is over the pond's middle, on the line of column 40.
        let (line, _) = point(40, -40);
        for up_east in [true, false] {
            for hair in [-1e-5f32, -1e-6, 0.0, 1e-6, 1e-5] {
                let edge = line + hair;
                let (west, east) = if up_east { (0.15, 0.45) } else { (0.45, 0.15) };
                let t = pond(&[
                    slab(-1.0, -9.0, edge, -7.0, -5.0, west),
                    slab(edge, -9.0, 15.9, -7.0, -5.0, east),
                ]);
                let what = format!("up east {up_east}, hair {hair}");
                let (routes, _, t) = check(&t);
                assert!(t.float_height(line, -8.0).is_some(), "deep under the step");
                let shore = routes
                    .locate(&t, at(-8.0, 0.0, -8.0))
                    .unwrap_or_else(|| panic!("{what}: the shore"));
                let far = routes
                    .locate(&t, at(13.0, east, -8.0))
                    .unwrap_or_else(|| panic!("{what}: the far end"));
                assert!(
                    reach(&routes, shore, &any_block).contains(&far),
                    "{what}: out over the step"
                );
                assert!(
                    reach(&routes, far, &any_block).contains(&shore),
                    "{what}: back over it"
                );
            }
        }
        // One point: the upper level begins a tenth of a millimetre past it.
        let (x, z) = point(40, -40);
        let t = pond(&[
            slab(-1.0, -9.0, x + 1e-4, -7.0, -5.0, 0.2),
            slab(x + 1e-4, -9.0, 15.9, -7.0, -5.0, 0.5),
        ]);
        assert_eq!(t.support(x, z, 0.5, 0.0), 0.2, "the point is on the lower");
        let upper = Floor::Top(band(0.5));
        assert_eq!(floor_at(&t, x, z, 0.5), Some((0.5, upper)));
        assert_eq!(no_place(&t, x, z, 0.5, upper), None);
        // Not on the bed under it. And a block that says there is a floor in
        // the air over the open water beside the jetty is told there is none:
        // that a top is there is asked before what stands on it.
        assert!(no_place(&t, x, z, t.ground(x, z), Floor::Ground).is_some());
        let (bx, bz) = point(40, -30);
        assert!(t.float_height(bx, bz).is_some() && t.deck_at(bx, bz, 0.5).is_none());
        let (tile, (lx, lz)) = tile_of(40, -30);
        let in_the_air = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ground: false,
            band: band(0.5),
            doors: [NO_DOOR; 2],
        };
        let map = Routes::from_parts(vec![in_the_air], vec![Vec::new()]);
        let found = places(&map, &t, 0..1, 5).1;
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("no floor of its block's kind"),
            "{found:?}"
        );
    }

    /// Where a body stands on the map (`Routes::locate`): on a floor of the
    /// lattice point nearest it, no further over or under its feet than a
    /// hand and a half. Not for a body under the ground, and not on a kerb
    /// that holds the point half a metre over the feet of a body at its
    /// foot. (What a step that ended at the body's spot came to was taken
    /// as it came, a step up included, and since a step's end is lifted
    /// onto the ground wherever no top is, a body any depth under the
    /// ground stood on it. The fourth read of 2026-12-29.)
    #[test]
    fn a_body_under_the_ground_or_at_the_foot_of_a_high_kerb_is_nowhere_on_the_map() {
        let (routes, _, t) = check(&plate(&[
            slab(4.0, 2.0, 17.0, 17.0, 0.0, 0.45),
            slab(4.0, -17.0, 17.0, -2.0, 0.0, 0.2),
        ]));
        let (x, z) = point(0, 0);
        let home = routes.locate(&t, at(x, 0.0, z)).expect("on the ground");
        for (y, found) in [
            (0.2, true),
            (-0.004, true),
            (-0.2, true),
            (-0.31, false),
            (-0.6, false),
            (-3.0, false),
            (-50.0, false),
        ] {
            let block = routes.locate(&t, at(x, y, z));
            assert_eq!(block, found.then_some(home), "feet at {y}");
        }
        // A step's end is on the ground it is no more than a step under.
        assert_eq!(routes.stepped_to(&t, at(x, -0.45, z)), Some(home));
        assert_eq!(routes.stepped_to(&t, at(x, -0.55, z)), None);
        assert_eq!(floor_at(&t, x, z, -50.0), None);
        // At the foot of the high kerb: the lattice point nearest the body
        // is on the kerb, 0.45 m over its feet.
        let (kx, kz) = point(20, 40);
        assert!((4.0..4.1).contains(&kx) && t.support(kx, kz, 0.0, STEP_UP) == 0.45);
        let beside = at(3.99, 0.0, kz);
        assert_eq!(super::super::on(beside.x, beside.z), (20, 40));
        assert_eq!(routes.locate(&t, beside), None);
        let on_it = routes.locate(&t, at(kx, 0.45, kz)).expect("on the kerb");
        assert_eq!(
            routes.stepped_to(&t, beside),
            Some(on_it),
            "a step that ended there came onto it"
        );
        // Asked for the place nearest it, it is told the ground beside it.
        let (_, nearest) = routes.near(&t, beside, 1.0).expect("a place near it");
        assert!(nearest.y == 0.0 && nearest.x < 4.0, "{nearest:?}");
        // At the foot of the low kerb, the kerb is its place.
        let (lx, lz) = point(20, -40);
        let low = routes.locate(&t, at(lx, 0.2, lz)).expect("on the low kerb");
        assert_eq!(routes.locate(&t, at(3.99, 0.0, lz)), Some(low));
    }

    /// The walk of everything (`walk`) is what says whether a made map is
    /// kept. It asks a map of the whole plate what it lacks and what it has
    /// too much of, and a window's map neither: at its edge a window's map
    /// lacks whatever lies beyond. What is wrong in a map it asks of both.
    /// And it says the same on one core as on many.
    #[test]
    fn the_walk_of_everything_asks_a_whole_map_what_a_windows_map_is_not_asked() {
        let (routes, _, t) = check(&cliff());
        let whole_plate = walk(&routes, &t, &anywhere, None, 1);
        assert_eq!(whole_plate.faults, 0);
        assert_eq!(whole_plate, walk(&routes, &t, &anywhere, None, 7));
        // The east tiles alone, begun on the plateau: a window's map.
        let east = Some((P2::new(1.0, -15.0), P2::new(15.0, 15.0)));
        let above = |x: f32, _: f32| x > 2.0;
        let (part, _) = make(&t, &above, east, 4, &quiet);
        let as_a_window = walk(&part, &t, &above, east, 3);
        assert_eq!(as_a_window.faults, 0, "{as_a_window:#?}");
        assert!(as_a_window.asked > 0);
        // Asked as the map of the whole plate, it lacks the ground the feet
        // come down to at the cliff's foot.
        let as_the_whole = walk(&part, &t, &above, None, 3);
        assert!(as_the_whole.faults > 0 && as_the_whole.asked > as_a_window.asked);
        assert!(
            as_the_whole
                .shown
                .iter()
                .all(|line| line.contains("the feet come to a place the map lacks")),
            "{as_the_whole:#?}"
        );
        assert_eq!(as_the_whole, walk(&part, &t, &above, None, 1));
        // The walk that goes as a making goes says the same whichever way
        // round it is handed the blocks a making begins in: here two, one
        // in each tile, that step onto the one face, and whichever went
        // down it first is named in every line. (Held until now only by
        // which of three cores happened to finish first: the fifth read of
        // 2026-12-29.)
        let (_, _, entered) = missing(&part, &t, 0..part.block_count(), 50);
        let mut begun: Vec<u32> = plate_tiles(&t)
            .into_iter()
            .flat_map(|tile| unbegun(&part, &t, &above, tile, 50).2)
            .collect();
        assert!(
            begun.len() >= 2 && begun.first() != begun.last(),
            "{begun:?}"
        );
        let forth = unreached(&part, &t, &begun, &entered, 50);
        assert!(!forth.1.is_empty());
        begun.reverse();
        assert_eq!(forth, unreached(&part, &t, &begun, &entered, 50));
        // And begun everywhere, the low ground west of the face as well:
        // `unbegun` says so, of every lattice point of it.
        let lacking = walk(&part, &t, &anywhere, None, 3);
        assert_eq!(lacking.faults, as_the_whole.faults + 60 * 160);
        // What is wrong in a map is asked of a window's too: a place on the
        // face.
        let (tile, (lx, lz)) = tile_of(-10, 5);
        let on_the_face = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let wrong = Routes::from_parts(vec![on_the_face], vec![Vec::new()]);
        let west = Some((P2::new(-15.0, -15.0), P2::new(-1.0, 15.0)));
        let found = walk(&wrong, &t, &anywhere, west, 2);
        assert_eq!(found.faults, 1, "{found:#?}");
        assert!(found.shown[0].contains("is on a face"));
        // A roof nothing leads up to: too much, for the map of the whole
        // plate, and nothing a window's map is asked.
        let (routes, _, t) = check(&plate(&[slab(4.0, 4.0, 6.0, 6.0, 0.0, 3.0)]));
        let (ix, iz) = super::super::on(5.0, 5.0);
        let (tile, (lx, lz)) = tile_of(ix, iz);
        let roof = Block {
            tile,
            x0: lx,
            z0: lz,
            x1: lx,
            z1: lz,
            ground: false,
            band: band(3.0),
            doors: [NO_DOOR; 2],
        };
        let map = with_a_block(&routes, roof);
        let found = walk(&map, &t, &anywhere, None, 3);
        // That no walk comes to it, and its eight steps onto the rest of the
        // roof, which the map lacks.
        assert_eq!(found.faults, 9, "{found:#?}");
        assert!(found
            .shown
            .iter()
            .any(|line| line.contains("no walk comes to it")));
        let window = Some((P2::new(1.0, 1.0), P2::new(15.0, 15.0)));
        assert_eq!(walk(&map, &t, &anywhere, window, 3).faults, 0);
        // A map of nothing: the whole plate's lacks every place a making
        // begins, and a window's is asked nothing at all.
        let nothing = Routes::from_parts(Vec::new(), Vec::new());
        let found = walk(&nothing, &t, &anywhere, None, 3);
        assert!(
            found.faults > 20_000 && found.shown.len() == 20,
            "{found:#?}"
        );
        assert_eq!(walk(&nothing, &t, &anywhere, window, 3), Walked::default());
    }
    /// What the walk down a face does not come to, said plainly. A strip of
    /// ground and a terrace beside it, both falling away to the north at
    /// forty degrees, with a face between them: the terrace lies seven
    /// metres over the strip all the way along. A creature on the strip
    /// that makes for a spot on the terrace further down the hill walks a
    /// slant across the face that never rises, and gets there. The lattice
    /// has no such step: of its eight ways the one to the north goes
    /// straight down the face, the one to the north-east rises, and nothing
    /// lies between. So a map begun on the strip does not hold the terrace,
    /// and no walk says so, the walks going down a face as the making does.
    /// (The fourth read of 2026-12-29: the making's own account had said the
    /// ground a walk comes down to is in the map wherever one does.)
    #[test]
    fn ground_only_a_slant_across_a_face_comes_to_is_not_in_the_map() {
        let heights: Vec<f32> = (0..=8)
            .flat_map(|iz| {
                (0..=8).map(move |ix| {
                    let z = -16.0 + 4.0 * iz as f32;
                    0.865 * z + if ix >= 4 { 7.0 } else { 0.0 }
                })
            })
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -30.0, heights).expect("a ground");
        let (fx, fz) = point(-10, 5);
        assert!((-4.0..0.0).contains(&fx) && is_face(&t, fx, fz));
        assert!(!is_face(&t, -8.0, 0.5) && !is_face(&t, 8.0, 0.5));
        // The feet: from the strip, a slant across the face and down to the
        // terrace, by steps a lattice step long.
        let on = |x: f32, z: f32| at(x, t.ground(x, z), z);
        let (from, to) = (on(-4.5, 12.0), on(0.5, 1.0));
        assert!(to.y < from.y);
        let mut here = from;
        let mut steps = 0;
        while here.xz_distance_to(to) > CELL {
            let far = here.xz_distance_to(to);
            let next = at(
                here.x + (to.x - here.x) / far * CELL,
                here.y,
                here.z + (to.z - here.z) / far * CELL,
            );
            let there = feet_step(&t, here, next).expect("a step of the slant");
            assert!(there.y <= here.y, "it never rises: {here:?} to {there:?}");
            here = there;
            steps += 1;
            assert!(steps < 200);
        }
        assert!(here.x > 0.0 && steps > 50, "{here:?} after {steps} steps");
        // The map begun on the strip: the face is gone down (onto its first
        // column and off it again, the way back being a step down), and the
        // terrace is not in it. Begun there as well, it is.
        let strip = |x: f32, _: f32| x < -6.0;
        let (routes, stats) = make(&t, &strip, None, 4, &quiet);
        sound(&routes, &t);
        agrees(&routes, &stats, &t, &whole(&t, &strip));
        assert!(stats.descended > 0);
        assert!(routes.locate(&t, from).is_some());
        assert_eq!(routes.locate(&t, to), None);
        assert_eq!(lacks(&routes, &t, &strip), Vec::<String>::new());
        let (routes, _, _) = check(&t);
        assert!(routes.locate(&t, to).is_some());
    }

    /// A mat a centimetre thick does not cut the map along its edge. A floor
    /// five metres up, and over its west half a mat a centimetre thick whose
    /// edge runs along a column of the lattice: two millimetres short of it,
    /// on it, two millimetres past it. A step onto that column ends on the
    /// floor with the mat a hair from the feet and a centimetre over them,
    /// or the point itself is on the mat and the step ends a hair off it.
    /// Either way the feet are on a floor of the point. (Five metres up the
    /// float's sum of the feet and a centimetre comes to the mat's height,
    /// and the float's difference of the two comes to more than a
    /// centimetre: asked both ways, the mat was looked at, not taken, and
    /// nothing else was looked at. The column had no place, every step onto
    /// it was dropped, and the two halves of the floor were joined only
    /// round by the ground. No walk told of it: they ask the same question.
    /// The fifth read of 2026-12-29.)
    #[test]
    fn a_mat_a_centimetre_thick_does_not_cut_the_map_along_its_edge() {
        // The floor's height and the mat's: the sum comes to the mat, and
        // the difference to more than a centimetre.
        let (floor, mat) = (5.0f32, 5.01f32);
        assert!(floor + ARRIVES_WITHIN >= mat && mat - floor > ARRIVES_WITHIN);
        let (column, _) = point(5, 0);
        for mat_ends in [column - 0.002, column, column + 0.002] {
            let t = Terrain::flat(8, 4.0, 4.95).with_obstacles(Arc::new(
                Obstacles::from_prisms(&[
                    slab(-6.0, -6.0, 6.0, 6.0, 4.9, floor),
                    slab(-6.0, -6.0, mat_ends, 6.0, floor, mat),
                ])
                .expect("good prisms"),
            ));
            let (routes, _, t) = check(&t);
            let what = format!("the mat ends at {mat_ends}");
            // Every point of the column over the floor has its place on it.
            for iz in -25..=25 {
                assert!(
                    routes.at_floor(5, iz, Floor::Top(band(floor))).is_some(),
                    "{what}: no place at ({column}, {})",
                    point(5, iz).1
                );
            }
            // And the two halves are one piece over the floor itself.
            let west = routes
                .locate(&t, at(point(-10, 0).0, mat, 0.03))
                .unwrap_or_else(|| panic!("{what}: on the mat"));
            let east = routes
                .locate(&t, at(point(15, 0).0, floor, 0.03))
                .unwrap_or_else(|| panic!("{what}: on the floor"));
            let on_the_floor = |b: &Block| !b.ground;
            assert!(
                reach(&routes, west, &on_the_floor).contains(&east),
                "{what}"
            );
            assert!(
                reach(&routes, east, &on_the_floor).contains(&west),
                "{what}"
            );
        }
    }

    /// A making begins only where a body put down has room. Three slabs: a
    /// low one that holds a lattice point, a second two centimetres higher
    /// (the same floor, by its band) that ends two millimetres short of the
    /// point, and a third, 0.81 m high, that begins 0.15 m past it. A body
    /// put at the point rests on the first, 0.30 m up, where the third is
    /// 0.51 m over its feet and a wall it stands in: the server puts no body
    /// there. The point's floor is given at the second's height, 0.32 m,
    /// where the third is a step: asked only there, a making began a place,
    /// with a way out up onto the third that feet at the point do not take.
    /// (No step comes to it: one from the second slab ends on the first, in
    /// the wall, and slides. The fifth read of 2026-12-29.)
    #[test]
    fn a_making_begins_only_where_a_body_put_down_has_room() {
        let (px, pz) = point(10, 0);
        let t = plate(&[
            slab(1.0, -1.0, 3.0, 1.0, 0.0, 0.30),
            slab(1.0, -1.0, px - 0.002, 1.0, 0.0, 0.32),
            slab(px + 0.15, -1.0, 4.5, 1.0, 0.0, 0.81),
        ]);
        let at_the_point = |y: f32| {
            t.obstacles()
                .is_free_at(P2::new(px, pz), BODY_RADIUS, Span::on_foot(y))
        };
        // Where the body rests it has no room; where its floor is given, it
        // has, and that is a place by every other rule.
        assert_eq!(t.support(px, pz, 0.0, STEP_UP), 0.30);
        assert!(!at_the_point(0.30) && at_the_point(0.32));
        let floor = Floor::Top(band(0.30));
        assert_eq!(floor_at(&t, px, pz, 0.30), Some((0.32, floor)));
        assert_eq!(no_place(&t, px, pz, 0.32, floor), None);
        assert_eq!(begun_at(&t, px, pz), None);
        // A point of the second slab, clear of the third, is begun from.
        let (qx, _) = point(6, 0);
        assert_eq!(begun_at(&t, qx, pz), Some((0.32, floor)));
        let (routes, _, t) = check(&t);
        assert_eq!(routes.at_floor(10, 0, floor), None);
        assert!(routes.at_floor(6, 0, floor).is_some());
        // And nothing leads up onto the third slab: it is in no map.
        let (cx, _) = point(15, 0);
        assert_eq!(routes.locate(&t, at(cx, 0.81, pz)), None);
    }

    /// What a making lost is counted. A tile's flood steps out across its
    /// border, walks on down a face into the tile beyond, and comes off a
    /// face onto a place there; the rounds hand each of those to the tile
    /// beyond until it has it, and a step that tile never came to have is
    /// one the making lost (the tool writes no map that lost one). Here the
    /// tiles are flooded one by one, as the rounds do it, and the tile
    /// beyond is left out, flooded from nothing, or flooded from what it was
    /// handed. (Every test asked only that nothing was lost in a making that
    /// works, and with the counting taken out all of them passed: the fifth
    /// read of 2026-12-29.)
    #[test]
    fn what_a_making_lost_is_counted() {
        let nowhere = |_: f32, _: f32| false;
        let cuts_of = |cuts: Vec<Cut>| -> BTreeMap<(i16, i16), Cut> {
            cuts.into_iter()
                .map(|cut| ((cut.tile.1, cut.tile.0), cut))
                .collect()
        };
        let everywhere = |_: (i16, i16)| true;

        // Steps across a border: an open plate, begun in its north-west tile.
        let t = plate(&[]);
        let begin = |x: f32, z: f32| x < 0.0 && z < 0.0;
        let home = || flood_tile(&t, (-1, -1), &[], &[], &begin);
        let stepped_out = home().crossings.len();
        // Into the tile to the east and into the one to the south, each:
        // eighty straight, and seventy-nine by each of two corner ways. And
        // one across the corner of the four tiles.
        assert_eq!(stepped_out, 2 * (80 + 2 * 79) + 1);
        let into = |tile: (i16, i16)| -> Vec<Entry> {
            let mut handed: Vec<Entry> = home()
                .crossings
                .iter()
                .filter(|c| tile_of(c.to.0, c.to.1).0 == tile)
                .map(|c| (c.to.0, c.to.1, c.y, c.to.2))
                .collect();
            handed.sort_unstable_by_key(|e| (e.0, e.1, e.3));
            handed.dedup_by_key(|e| (e.0, e.1, e.3));
            handed
        };
        // The tiles beyond not flooded at all: every step out is lost, and
        // none of them where those tiles are not the making's.
        let alone = cuts_of(vec![home()]);
        assert_eq!(lost_exits(&alone, &everywhere), stepped_out);
        assert_eq!(lost_exits(&alone, &|tile| tile == (-1, -1)), 0);
        // And that is what a making says it lost (`tally`), beside what its
        // floods did.
        let mut stats = Stats::default();
        tally(&mut stats, &alone, &everywhere);
        assert_eq!(stats.lost_exits, stepped_out);
        assert_eq!((stats.places, stats.links), (home().places, home().links));
        assert!(stats.places > 0 && stats.links > 0);
        // The tile to the east flooded from nothing: the steps into it are
        // lost, and no others where only those two tiles are the making's.
        let east_only = |tile: (i16, i16)| tile == (-1, -1) || tile == (0, -1);
        let to_the_east = home()
            .crossings
            .iter()
            .filter(|c| tile_of(c.to.0, c.to.1).0 == (0, -1))
            .count();
        assert_eq!(to_the_east, 80 + 2 * 79);
        let empty = cuts_of(vec![home(), flood_tile(&t, (0, -1), &[], &[], &nowhere)]);
        assert_eq!(lost_exits(&empty, &east_only), to_the_east);
        // Flooded from what it was handed, it has them all.
        let handed = cuts_of(vec![
            home(),
            flood_tile(&t, (0, -1), &into((0, -1)), &[], &nowhere),
        ]);
        assert_eq!(lost_exits(&handed, &east_only), 0);

        // A walk down a face that leaves its tile: the cliff, whose plateau
        // is in the east tiles and whose face is in the west ones.
        let t = cliff();
        let above = |x: f32, _: f32| x > 2.0;
        let top = || flood_tile(&t, (0, -1), &[], &[], &above);
        let west = |tile: (i16, i16)| tile.0 == -1;
        let down: Vec<FacePoint> = top()
            .descents_out
            .iter()
            .copied()
            .filter(|d| tile_of(d.0, d.1).0 == (-1, -1))
            .collect();
        assert!(down.len() >= 80 && top().landings_out.is_empty());
        let alone = cuts_of(vec![top()]);
        assert_eq!(lost_exits(&alone, &west), top().descents_out.len());
        assert_eq!(lost_exits(&alone, &|tile| tile == (-1, -1)), down.len());
        let gone_on = cuts_of(vec![top(), flood_tile(&t, (-1, -1), &[], &down, &nowhere)]);
        assert_eq!(lost_exits(&gone_on, &|tile| tile == (-1, -1)), 0);
        // The tile beyond flooded, and not from the walk handed to it: it
        // has the low ground, and has not gone down the face.
        let low = |x: f32, _: f32| x < -6.0;
        let not_gone_on = cuts_of(vec![top(), flood_tile(&t, (-1, -1), &[], &[], &low)]);
        assert_eq!(
            lost_exits(&not_gone_on, &|tile| tile == (-1, -1)),
            down.len()
        );

        // A place come off a face onto in the tile beyond: the same cliff
        // the other way round, its face in the west tiles and its foot on
        // the first column of the east ones.
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| (0..=8).map(|ix| if ix <= 3 { 10.0 } else { 0.0 }))
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).expect("a ground");
        let high = |x: f32, _: f32| x < -6.0;
        let top = || flood_tile(&t, (-1, -1), &[], &[], &high);
        let east = |tile: (i16, i16)| tile == (0, -1);
        let mut landed: Vec<Entry> = top()
            .landings_out
            .iter()
            .copied()
            .filter(|e| tile_of(e.0, e.1).0 == (0, -1))
            .collect();
        landed.sort_unstable_by_key(|e| (e.0, e.1, e.3));
        assert!(landed.len() >= 80, "{}", landed.len());
        let alone = cuts_of(vec![top()]);
        assert_eq!(lost_exits(&alone, &east), landed.len());
        let begun_from = cuts_of(vec![top(), flood_tile(&t, (0, -1), &landed, &[], &nowhere)]);
        assert_eq!(lost_exits(&begun_from, &east), 0);
    }

    /// A tile flooded again goes on down every face it was ever handed. A
    /// plateau in the west, a face down from it, and low ground in the east
    /// that a wall parts in two as far as the line between the north tiles
    /// and the south ones. Begun in a corner of the plateau, the north-east
    /// tile is handed the walk down the face by the first round and comes
    /// to the low ground at the face's foot; the ground beyond the wall it
    /// is handed only later, round by the south-east tile, and is flooded
    /// again for it. That last flood is the one kept, and it begins from
    /// nothing but what the tile was handed: the walk down the face as well
    /// as the steps in from the south. (Tested for places stepped to only;
    /// with the walks down faces kept for one round every test passed. The
    /// fifth read of 2026-12-29.)
    #[test]
    fn a_tile_flooded_again_goes_on_down_every_face_it_was_ever_handed() {
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| (0..=8).map(|ix| if ix <= 4 { 10.0 } else { 0.0 }))
            .collect();
        let t = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights)
            .expect("a ground")
            .with_obstacles(Arc::new(
                Obstacles::from_prisms(&[Prism::rect(8.0, -17.0, 8.4, 0.0, 0.0, 3.0)])
                    .expect("a good prism"),
            ));
        let (fx, fz) = point(10, -40);
        assert!((0.0..4.0).contains(&fx) && is_face(&t, fx, fz));
        let corner = |x: f32, z: f32| (-12.0..-8.0).contains(&x) && (-12.0..-8.0).contains(&z);
        let (routes, stats) = make(&t, &corner, None, 4, &quiet);
        // The four tiles; then the three the first round handed something;
        // then the north-east one again, for the ground beyond the wall.
        assert_eq!(
            (stats.rounds, stats.floods, stats.lost_exits),
            (3, 4 + 3 + 1, 0),
            "{stats:?}"
        );
        sound(&routes, &t);
        assert_eq!(lacks(&routes, &t, &corner), Vec::<String>::new());
        agrees(&routes, &stats, &t, &whole(&t, &corner));
        let foot = routes
            .locate(&t, at(6.0, 0.0, -8.0))
            .expect("the face's foot");
        let beyond = routes
            .locate(&t, at(12.0, 0.0, -8.0))
            .expect("beyond the wall");
        assert_eq!(
            routes.block(foot).map(|b| b.tile),
            routes.block(beyond).map(|b| b.tile),
            "one tile holds both"
        );
        // One piece, round the wall's end in the tile to the south.
        assert!(reach(&routes, beyond, &any_block).contains(&foot));
        let home = routes
            .locate(&t, at(-10.0, 10.0, -10.0))
            .expect("where it began");
        // And no way out leads down the face to either.
        let from_home = reach(&routes, home, &any_block);
        assert!(!from_home.contains(&foot) && !from_home.contains(&beyond));
    }
}
