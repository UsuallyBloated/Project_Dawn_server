//! The route map (docs/design/mob_navigation.md in the client repo): where a
//! land creature's own feet walk, kept as blocks and the ways out of each.
//!
//! A lattice of standing places `CELL` apart is flooded by a creature's own
//! step (`routes/make.rs`), every door open, and cut into blocks: rectangles
//! of places in which each steps to its neighbours both ways, so a straight
//! walk inside one meets nothing. The lattice is then thrown away. What is
//! kept is each block's rectangle, which floor it lies on, the doors whose
//! shut leaf would stand in it, and its ways out: a stretch of its border
//! across which the feet step into a neighbouring block (one way only, where
//! the step back is not taken: the drop off a deck's edge), or one step from
//! corner to corner.
//!
//! A way out is made of clean steps only. Off the edge of a solid more than
//! a step high the feet do not step clean: the body still overlaps the solid
//! it left and slides clear of it (`Feet::step_to`). A creature walking
//! straight at something takes that step; the map has no way there, so a
//! route down off a wall leads round by its stair. And a floor that only
//! such a slide comes to (a lower roof beside a higher one, with no stair of
//! its own) has no place in the map, unless a making begins on it.
//!
//! The map says where to aim, never where a creature may step. Every step on
//! a route is still taken by the creature's own feet, and one that is refused
//! is refused; a wrong map leaves a creature held, never somewhere new.
//!
//! No creature uses it yet (slice 1 of the design's section 7).

pub mod file;
pub mod make;
#[cfg(test)]
mod proofs;
pub mod search;

use super::connection::Vec3f;
use super::obstacles::{P2, STEP_UP};
use super::terrain::Terrain;

/// How far apart the lattice's standing places are, metres.
pub const CELL: f32 = 0.2;
/// Where the lattice's lines lie, off the round numbers walls are built on:
/// a line exactly at touching distance from a wall is walked at one step
/// length and not at another (the trial, 2026-12-28).
pub const PHASE: (f32, f32) = (0.07, 0.03);
/// Lattice points along one side of a tile (64 m). The flood is made a tile
/// at a time and no block lies in two.
pub const TILE: i32 = 320;
/// How high a band is (`band`): the tops of one band at one lattice point
/// are one floor, the highest of them. Less than any stair's rise: where the
/// tread below runs on under the tread above, a body stands on either, and
/// they are two places. (At a quarter of a metre they were one, at the upper
/// tread's height, where under a low ceiling only the lower has room for a
/// head.) Bands are fixed bins of this height, so two tops nearer than this
/// that lie either side of a bin's edge are two floors all the same.
pub const FLOOR_APART: f32 = 0.05;
/// No door (`Block::doors`).
pub const NO_DOOR: u16 = u16::MAX;

/// The eight ways of a step on the lattice: four straight, then four from
/// corner to corner.
pub const WAYS: [(i32, i32); 8] = [
    (1, 0),
    (-1, 0),
    (0, 1),
    (0, -1),
    (1, 1),
    (1, -1),
    (-1, 1),
    (-1, -1),
];

/// The way back of each of the eight ways.
pub const BACK: [usize; 8] = [1, 0, 3, 2, 7, 6, 5, 4];

/// Where the lattice point `(ix, iz)` is.
pub fn point(ix: i32, iz: i32) -> (f32, f32) {
    (ix as f32 * CELL + PHASE.0, iz as f32 * CELL + PHASE.1)
}

/// The lattice point nearest `(x, z)`.
pub fn on(x: f32, z: f32) -> (i32, i32) {
    (
        ((x - PHASE.0) / CELL).round() as i32,
        ((z - PHASE.1) / CELL).round() as i32,
    )
}

/// Which floor a height is at a lattice point (`FLOOR_APART`). (Heights
/// past 1,600 m either way are all one floor each: no ground is that high.)
pub fn band(y: f32) -> i16 {
    (y / FLOOR_APART).round() as i16
}

/// The tile a lattice point lies in, and where in it. For a lattice point
/// whose tile has a number (`has_a_tile`): further out the number does not
/// fit and comes round again, so whoever asks about a spot it was given asks
/// that first (`lattice_of`).
pub fn tile_of(ix: i32, iz: i32) -> ((i16, i16), (u16, u16)) {
    debug_assert!(has_a_tile(ix, iz), "no tile for ({ix}, {iz})");
    (
        (ix.div_euclid(TILE) as i16, iz.div_euclid(TILE) as i16),
        (ix.rem_euclid(TILE) as u16, iz.rem_euclid(TILE) as u16),
    )
}

/// Whether a tile's number is one a block may have: in from both ends of the
/// range, so the tile a step out of it ends in has a number too.
fn tile_in_range(tile: (i16, i16)) -> bool {
    let inside = |t: i16| t > i16::MIN && t < i16::MAX;
    inside(tile.0) && inside(tile.1)
}

/// Whether the lattice point `(ix, iz)` lies in a tile that has a number.
pub fn has_a_tile(ix: i32, iz: i32) -> bool {
    let fits = |i: i32| i16::try_from(i.div_euclid(TILE)).is_ok();
    fits(ix) && fits(iz)
}

/// The lattice point nearest `pos`, for a spot the map could have a place
/// at: three numbers, on the plate, in a tile that has a number. Anywhere
/// else has no place, and nothing further is asked of it. (A spot four
/// thousand kilometres out came round to a tile on the plate, and one further
/// still overflowed the search round it; the review of 2026-12-29.)
pub(crate) fn lattice_of(terrain: &Terrain, pos: Vec3f) -> Option<(i32, i32)> {
    let a_spot = pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite();
    if !(a_spot && terrain.on_plate(pos.x, pos.z)) {
        return None;
    }
    let (ix, iz) = on(pos.x, pos.z);
    has_a_tile(ix, iz).then_some((ix, iz))
}

/// How near the floor it comes to rest on a step ends, metres: it ends
/// within a millimetre of the lattice point, and no ground a foot takes is
/// steeper than two in one.
pub(crate) const ARRIVES_WITHIN: f32 = 0.01;

/// Which floor of a lattice point a place is on: the bare ground, or the
/// tops of one band (`band`). There is one place to a floor, whichever way
/// the flood came to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Floor {
    Ground,
    Top(i16),
}

/// The floor of the lattice point `(x, z)` that a step ending there with the
/// feet at `y` came to, and that floor's height at the point: a top at the
/// point at that height (`top_at`; the highest of its band), or the bare
/// ground. `None` where the feet are on neither: over the point there is no
/// floor at that height, and that is no place of the map.
///
/// A place is the point and its floor, and never the height a step happened
/// to end at. Two steps onto one spot of a hillside end a hair apart in
/// height; told apart by that, a spot whose ground lies on a band's edge was
/// two places, and its blocks lay one over the other (found by the walk of
/// the whole zone, 2026-12-29).
///
/// And the floor is one a body at the point itself rests on. A step ends a
/// hair off the point. Where the edge of a kerb, a doorstep or a tread no
/// more than a step high lies along a line of the lattice, a step from the
/// low side ends on the low floor beside it, and the point itself is on the
/// kerb: the feet of a body there rest on the kerb's top (`Terrain::support`,
/// the feet's own rule), and that is the place the step came to. (Taken for
/// a place on the low floor, such a point was a place under the kerb; refused
/// as one, a row of them shut the doorway of every building in Coldrun whose
/// doorstep ends on a lattice line, twenty-eight named rooms in four
/// buildings: the making of 2026-12-29.)
///
/// The feet are lifted so once, onto the highest top a step over them that
/// holds the point, which is all a step's end is ever short of: a top
/// further up is a wall to the feet that took the step, and they did not end
/// a hair from a point it holds. And by a step at the most, the ground
/// included: feet deep under the ground are on no floor of the point. (The
/// ground is the footing wherever no top is, however far over the feet, and
/// was taken for one: a body any depth under the ground was told it stood
/// on it. The fourth read of 2026-12-29.)
///
/// A top no more than a centimetre over the feet lifts them nowhere: it is
/// their floor as they stand, and the centimetre is asked from where they
/// are, never from a footing they were lifted to (a hair is not added to a
/// hair).
///
/// Feet that rest on a top are always on a floor of the point: the top they
/// rest on is looked at with the rest, and each bound of "within a
/// centimetre" is asked once. (The upper one was asked twice, of `top_at` as
/// a height and then again as a difference, and the two round apart: a top
/// exactly a centimetre over feet five metres up passed the one and failed
/// the other, no other top was then looked at, and feet standing on a floor
/// were on none. Along the edge of a mat or a threshold a centimetre thick
/// that is a row of the lattice with no place, and the map cut in two there.
/// The fifth read of 2026-12-29.)
pub(crate) fn floor_at(terrain: &Terrain, x: f32, z: f32, y: f32) -> Option<(f32, Floor)> {
    let ground = terrain.ground(x, z);
    let footing = terrain.support(x, z, y, STEP_UP);
    let y = if footing > y + ARRIVES_WITHIN && footing <= y + STEP_UP {
        footing
    } else {
        y
    };
    // No higher than a centimetre over the feet is `top_at`'s own bound.
    let top = top_at(terrain, x, z, y + ARRIVES_WITHIN)
        .filter(|top| *top > ground && *top >= y - ARRIVES_WITHIN);
    if let Some(top) = top {
        let of = band(top);
        return top_of_band(terrain, x, z, of).map(|top| (top, Floor::Top(of)));
    }
    ((ground - y).abs() <= ARRIVES_WITHIN).then_some((ground, Floor::Ground))
}

/// A rectangle of standing places on one floor, each stepping to its
/// neighbours in it both ways.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// The tile it lies in.
    pub tile: (i16, i16),
    /// Its lattice points within the tile, both ends in it.
    pub x0: u16,
    pub z0: u16,
    pub x1: u16,
    pub z1: u16,
    /// Every place of it is on the bare ground, at the ground's own height.
    pub ground: bool,
    /// Which floor its places are on (`band`), for a block that is not on
    /// the ground: they are all within `FLOOR_APART` of one height.
    pub band: i16,
    /// The doors whose shut leaf would touch a body standing in it
    /// (`NO_DOOR` for none): with one of them shut, nobody stands here.
    pub doors: [u16; 2],
}

impl Block {
    /// How many lattice points wide and deep it is.
    pub fn size(&self) -> (u32, u32) {
        (
            u32::from(self.x1 - self.x0) + 1,
            u32::from(self.z1 - self.z0) + 1,
        )
    }

    /// The lattice point of the place at `(lx, lz)` within its tile.
    pub fn lattice(&self, lx: u16, lz: u16) -> (i32, i32) {
        (
            i32::from(self.tile.0) * TILE + i32::from(lx),
            i32::from(self.tile.1) * TILE + i32::from(lz),
        )
    }

    /// Whether the lattice point `(lx, lz)` of its tile is one of its places.
    pub fn holds(&self, lx: u16, lz: u16) -> bool {
        (self.x0..=self.x1).contains(&lx) && (self.z0..=self.z1).contains(&lz)
    }

    /// Which floor its places are on.
    pub(crate) fn floor(&self) -> Floor {
        if self.ground {
            Floor::Ground
        } else {
            Floor::Top(self.band)
        }
    }
}

/// A way out of a block into another: `len` steps side by side across the
/// stretch of border the two share, or one step from corner to corner. Every
/// step of it is one a land creature's feet take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Way {
    /// The block it leads into.
    pub to: u32,
    /// Which of the eight `WAYS` its steps are.
    pub way: u8,
    /// The place its first step is taken from, a lattice point of the block's
    /// tile. For a straight way it lies on the block's border on that side,
    /// and the other steps are taken from the places after it along the
    /// border (rising z for a step along x, rising x for one along z).
    pub from: (u16, u16),
    /// How many steps side by side it is; one, for a corner way.
    pub len: u16,
}

impl Way {
    /// The place its step `k` is taken from (the first is step 0), a lattice
    /// point of the block's tile.
    pub fn place(&self, k: u16) -> (u16, u16) {
        match self.way {
            0 | 1 => (self.from.0, self.from.1.saturating_add(k)),
            2 | 3 => (self.from.0.saturating_add(k), self.from.1),
            _ => self.from,
        }
    }

    /// The place its last step is taken from.
    pub fn last(&self) -> (u16, u16) {
        self.place(self.len.saturating_sub(1))
    }

    /// Whether one of its steps is taken from the place `(lx, lz)`.
    pub fn takes(&self, lx: u16, lz: u16) -> bool {
        let run = |first: u16, at: u16| at >= first && at - first < self.len;
        match self.way {
            0 | 1 => lx == self.from.0 && run(self.from.1, lz),
            2 | 3 => lz == self.from.1 && run(self.from.0, lx),
            _ => (lx, lz) == self.from,
        }
    }

    /// Whether its steps run straight along x or z (and not corner to corner).
    pub fn straight(&self) -> bool {
        self.way < 4
    }
}

/// The whole map: the blocks, tile by tile, and the ways out of each.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Routes {
    blocks: Vec<Block>,
    /// Where each block's ways out begin in `ways`; one more entry than
    /// there are blocks.
    first_way: Vec<u32>,
    ways: Vec<Way>,
    /// Each tile that has blocks, in order, with its first block and how
    /// many it has.
    tiles: Vec<((i16, i16), u32, u32)>,
}

/// What it holds, in a line: a map of the zone printed whole is megabytes, and
/// a ground that holds one is printed wherever a test of a creature fails.
impl std::fmt::Debug for Routes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Routes({})", self.describe())
    }
}

impl Routes {
    /// A map from blocks in tile order (tile z, then tile x) and the ways
    /// out of each block, `ways[i]` being block i's.
    pub(crate) fn from_parts(blocks: Vec<Block>, ways: Vec<Vec<Way>>) -> Self {
        debug_assert_eq!(blocks.len(), ways.len());
        let mut first_way = Vec::with_capacity(blocks.len() + 1);
        let mut flat = Vec::with_capacity(ways.iter().map(Vec::len).sum());
        for mut of_block in ways {
            // One order whatever made them, so two maps of one ground are
            // equal and a map read back from its file is the map written.
            of_block.sort_unstable();
            of_block.dedup();
            first_way.push(flat.len() as u32);
            flat.extend(of_block);
        }
        first_way.push(flat.len() as u32);
        let mut tiles: Vec<((i16, i16), u32, u32)> = Vec::new();
        for (i, b) in blocks.iter().enumerate() {
            match tiles.last_mut() {
                Some((tile, _, count)) if *tile == b.tile => *count += 1,
                _ => tiles.push((b.tile, i as u32, 1)),
            }
        }
        Self {
            blocks,
            first_way,
            ways: flat,
            tiles,
        }
    }

    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    pub fn way_count(&self) -> usize {
        self.ways.len()
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    pub fn block(&self, i: u32) -> Option<&Block> {
        self.blocks.get(i as usize)
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// The ways out of block `i` (none for a block there is not).
    pub fn ways_out(&self, i: u32) -> &[Way] {
        let i = i as usize;
        match (self.first_way.get(i), self.first_way.get(i + 1)) {
            (Some(&a), Some(&b)) => &self.ways[a as usize..b as usize],
            _ => &[],
        }
    }

    /// The ways out of block `i`, with the number of the first among all the
    /// map's ways out (`way`): a way out's number is its place in that one
    /// list, the blocks' ways following one another in the blocks' order.
    pub fn ways_of(&self, i: u32) -> (u32, &[Way]) {
        let i = i as usize;
        match (self.first_way.get(i), self.first_way.get(i + 1)) {
            (Some(&a), Some(&b)) => (a, &self.ways[a as usize..b as usize]),
            _ => (0, &[]),
        }
    }

    /// The way out with the number `id` (`ways_of`).
    pub fn way(&self, id: u32) -> Option<&Way> {
        self.ways.get(id as usize)
    }

    /// The blocks of tile `tile`, with the index of the first.
    pub fn tile_blocks(&self, tile: (i16, i16)) -> (u32, &[Block]) {
        // Tiles are in (z, x) order.
        let key = |t: (i16, i16)| (t.1, t.0);
        match self
            .tiles
            .binary_search_by(|(t, _, _)| key(*t).cmp(&key(tile)))
        {
            Ok(k) => {
                let (_, first, count) = self.tiles[k];
                (
                    first,
                    &self.blocks[first as usize..(first + count) as usize],
                )
            }
            Err(_) => (0, &[]),
        }
    }

    /// The height of `block`'s place at the lattice point `(lx, lz)` of its
    /// tile: the ground's own there for a block on the ground, and for one
    /// that is not, the top of its band there (`top_of_band`). Where no top
    /// of that band holds the point it answers the ground's height: no block
    /// of a made map has such a place (the walk asks, `make::places`).
    pub fn height_at(&self, terrain: &Terrain, block: &Block, lx: u16, lz: u16) -> f32 {
        let (ix, iz) = block.lattice(lx, lz);
        let (x, z) = point(ix, iz);
        let ground = terrain.ground(x, z);
        if block.ground {
            ground
        } else {
            top_of_band(terrain, x, z, block.band).unwrap_or(ground)
        }
    }

    /// Where `block`'s place at the lattice point `(lx, lz)` of its tile is.
    pub fn place_at(&self, terrain: &Terrain, block: &Block, lx: u16, lz: u16) -> Vec3f {
        let (ix, iz) = block.lattice(lx, lz);
        let (x, z) = point(ix, iz);
        Vec3f {
            x,
            y: self.height_at(terrain, block, lx, lz),
            z,
        }
    }

    /// The block a body standing at `pos` is in: the one that holds the
    /// lattice point nearest it, on the floor it stands on. `None` where the
    /// map has no place (a perch, the water, a gap the lattice missed).
    ///
    /// It looks at that one lattice point only, and takes a floor of it no
    /// further over or under the body than `LOCATE_WITHIN`. So a body on the
    /// outer hand's breadth of a tread or a deck, whose nearest lattice point
    /// lies past the edge on the next tread (more than `LOCATE_WITHIN` up or
    /// down) or over the drop, is told `None`, or on a low stair the next
    /// tread's block: whoever needs the place a body is at wherever it
    /// stands asks `near`, which looks round it. The same for a body at the
    /// foot of a kerb that holds the point: a kerb no more than
    /// `LOCATE_WITHIN` over its feet is its place, a higher one is not.
    /// (What a step that ended at the body's spot came to, `stepped_to`, is
    /// asked first and held to that too: taken as it came, a body on the
    /// ground beside a kerb half a metre high was told the kerb's block. The
    /// fourth read of 2026-12-29.)
    pub fn locate(&self, terrain: &Terrain, pos: Vec3f) -> Option<u32> {
        let (ix, iz) = lattice_of(terrain, pos)?;
        let (tile, (lx, lz)) = tile_of(ix, iz);
        // Standing on a floor of the lattice point itself, it is that
        // floor's place; a little off it (on a slope, the ground under the
        // body is not the ground under the point), the nearest floor's.
        let stood_on = self.stepped_to(terrain, pos).filter(|&block| {
            self.block(block).is_some_and(|b| {
                (pos.y - self.height_at(terrain, b, lx, lz)).abs() <= LOCATE_WITHIN
            })
        });
        if stood_on.is_some() {
            return stood_on;
        }
        let (first, blocks) = self.tile_blocks(tile);
        let (x, z) = point(ix, iz);
        let ground = terrain.ground(x, z);
        let mut best: Option<(f32, u32)> = None;
        for (k, b) in blocks.iter().enumerate() {
            if !b.holds(lx, lz) {
                continue;
            }
            let off = if b.ground {
                (pos.y - ground).abs()
            } else {
                (pos.y - self.height_at(terrain, b, lx, lz)).abs()
            };
            if off <= LOCATE_WITHIN && best.is_none_or(|(o, _)| off < o) {
                best = Some((off, first + k as u32));
            }
        }
        best.map(|(_, i)| i)
    }

    /// The block of the place a step came to that ended at `there`, over a
    /// lattice point: the floor of that point the step came to rest on
    /// (`floor_at`, which is how the making itself tells one place from
    /// another), and the block that holds the point on that floor. `None`
    /// where the step ended on no floor of the point, or the map has no
    /// place there.
    pub fn stepped_to(&self, terrain: &Terrain, there: Vec3f) -> Option<u32> {
        let (ix, iz) = lattice_of(terrain, there)?;
        let (x, z) = point(ix, iz);
        let (_, floor) = floor_at(terrain, x, z, there.y)?;
        self.at_floor(ix, iz, floor)
    }

    /// The block that holds the lattice point `(ix, iz)` on `floor`, where
    /// the map has that place. For whoever knows the floor already: asked
    /// again by a height (`stepped_to`), a floor can come out another where
    /// three tops lie within a hand of each other at one point, since the
    /// height a floor is given back at is the highest top of its band and a
    /// top of the next band may lie within a step's rounding of that (the
    /// third read of 2026-12-29).
    pub(crate) fn at_floor(&self, ix: i32, iz: i32, floor: Floor) -> Option<u32> {
        if !has_a_tile(ix, iz) {
            return None;
        }
        let (tile, (lx, lz)) = tile_of(ix, iz);
        let (first, blocks) = self.tile_blocks(tile);
        blocks
            .iter()
            .position(|b| b.holds(lx, lz) && b.floor() == floor)
            .map(|k| first + k as u32)
    }

    /// The place of the map nearest `pos`, looking `within` metres round it
    /// over the ground (`NEAR_MOST` at the most, whatever is asked): the
    /// block, and where the place is. A body against a wall stands a hand
    /// off the lattice, and the lattice point nearest it may lie where nobody
    /// fits; the next one over is its place.
    ///
    /// A place counts when it is no further over or under the body than the
    /// steepest ground a foot takes rises in the distance to it (and
    /// `LOCATE_WITHIN` to begin with), and the nearest is the nearest in
    /// three dimensions: so the floor a body stands on is preferred to one
    /// over its head, and on a hillside the place a pace uphill is found.
    /// (Held to `LOCATE_WITHIN` at any distance, nothing more than a hand up
    /// or down a slope was a place at all; the review of 2026-12-29.) What it
    /// answers is where to aim: whether the body walks there is for its own
    /// feet to say.
    pub fn near(&self, terrain: &Terrain, pos: Vec3f, within: f32) -> Option<(u32, Vec3f)> {
        let (cx, cz) = lattice_of(terrain, pos)?;
        if !(within >= 0.0) {
            return None;
        }
        let within = within.min(NEAR_MOST);
        let steepest = super::terrain::SLOPE_LIMIT_DEG.to_radians().tan()
            * (1.0 + super::terrain::SLOPE_SLACK);
        let reach = (within / CELL).ceil() as i32 + 1;
        // The box of lattice points looked at. It is far smaller than a
        // tile, so it touches four tiles at the most; each one's blocks are
        // gone through once, and of each block only the places in the box.
        // (Every block of the tile was gone through again for every lattice
        // point of the box, some twelve hundred times; the second read of
        // 2026-12-29.)
        let (x0, x1, z0, z1) = (cx - reach, cx + reach, cz - reach, cz + reach);
        // The nearest so far: how far, then which (the lattice point, row
        // first, then the block), so that of two places equally near the
        // answer does not turn on the order blocks are kept in.
        let mut best: Option<((f32, i32, i32, u32), Vec3f)> = None;
        for tz in z0.div_euclid(TILE)..=z1.div_euclid(TILE) {
            for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
                let (Ok(tile_x), Ok(tile_z)) = (i16::try_from(tx), i16::try_from(tz)) else {
                    continue;
                };
                let (first, blocks) = self.tile_blocks((tile_x, tile_z));
                let (ox, oz) = (tx * TILE, tz * TILE);
                for (k, b) in blocks.iter().enumerate() {
                    let block = first + k as u32;
                    let lx0 = i32::from(b.x0).max(x0 - ox);
                    let lx1 = i32::from(b.x1).min(x1 - ox);
                    let lz0 = i32::from(b.z0).max(z0 - oz);
                    let lz1 = i32::from(b.z1).min(z1 - oz);
                    for lz in lz0..=lz1 {
                        for lx in lx0..=lx1 {
                            let (ix, iz) = (ox + lx, oz + lz);
                            let (x, z) = point(ix, iz);
                            let off = ((x - pos.x).powi(2) + (z - pos.z).powi(2)).sqrt();
                            if !(off <= within) {
                                continue;
                            }
                            let y = self.height_at(terrain, b, lx as u16, lz as u16);
                            let up = (pos.y - y).abs();
                            if up > LOCATE_WITHIN + off * steepest {
                                continue;
                            }
                            let this = (off * off + up * up, iz, ix, block);
                            let nearer = best.is_none_or(|(nearest, _)| {
                                this.0 < nearest.0
                                    || (this.0 == nearest.0
                                        && (this.1, this.2, this.3)
                                            < (nearest.1, nearest.2, nearest.3))
                            });
                            if nearer {
                                best = Some((this, Vec3f { x, y, z }));
                            }
                        }
                    }
                }
            }
        }
        best.map(|((_, _, _, block), at)| (block, at))
    }

    /// One line for the boot log.
    pub fn describe(&self) -> String {
        format!(
            "{} blocks, {} ways out, {} tiles",
            self.blocks.len(),
            self.ways.len(),
            self.tiles.len()
        )
    }

    /// Whether this is a map as a making gives one: every block a rectangle
    /// of a tile that has a number, the blocks in tile order, and every way
    /// out leading from its block's border (or from a place of it, for a
    /// corner way) into the block it names. A file's map is held to this
    /// before anything reads it (`file::parse`).
    pub fn check(&self) -> Result<(), String> {
        let side = TILE as u16;
        let mut last: Option<(i16, i16)> = None;
        for (i, b) in self.blocks.iter().enumerate() {
            if !(b.x0 <= b.x1 && b.x1 < side && b.z0 <= b.z1 && b.z1 < side) {
                return Err(format!("block {i} is no rectangle of its tile"));
            }
            // In from the ends of the range, so a step out of the tile ends
            // in the tile beside it and never comes round to the far end.
            if !tile_in_range(b.tile) {
                return Err(format!("block {i} lies in a tile with no number"));
            }
            if b.ground && b.band != 0 {
                return Err(format!("block {i} is on the ground and on a floor"));
            }
            if b.doors[0] == NO_DOOR && b.doors[1] != NO_DOOR {
                return Err(format!("block {i} has a second door and no first"));
            }
            let key = (b.tile.1, b.tile.0);
            if last.is_some_and(|before| key < before) {
                return Err(format!("block {i} is out of tile order"));
            }
            last = Some(key);
        }
        for (i, b) in self.blocks.iter().enumerate() {
            for way in self.ways_out(i as u32) {
                let Some(to) = self.blocks.get(way.to as usize) else {
                    return Err(format!("block {i} has a way out to no block"));
                };
                if way.to as usize == i || way.way > 7 || way.len == 0 {
                    return Err(format!("block {i} has a way out that is none: {way:?}"));
                }
                let (first, last) = (way.place(0), way.last());
                let from_the_border = match way.way {
                    0 => first.0 == b.x1,
                    1 => first.0 == b.x0,
                    2 => first.1 == b.z1,
                    3 => first.1 == b.z0,
                    _ => way.len == 1,
                };
                if !(from_the_border && b.holds(first.0, first.1) && b.holds(last.0, last.1)) {
                    return Err(format!("block {i}: {way:?} does not leave from its border"));
                }
                // Both ends step into the block it names; so do the steps
                // between, a block being a rectangle.
                for (lx, lz) in [first, last] {
                    let (tile, (nx, nz)) = Self::beyond(b, way.way, lx, lz);
                    if tile != to.tile || !to.holds(nx, nz) {
                        return Err(format!(
                            "block {i}: {way:?} does not lead into the block it names"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// The two ends of a way out of `block`, on the ground plane: the places
    /// its first and its last step are taken from.
    pub fn stretch(&self, block: &Block, way: &Way) -> (P2, P2) {
        let at = |(lx, lz): (u16, u16)| {
            let (ix, iz) = block.lattice(lx, lz);
            let (x, z) = point(ix, iz);
            P2::new(x, z)
        };
        (at(way.place(0)), at(way.last()))
    }

    /// The place a step by `way` from the lattice point `(lx, lz)` of
    /// `block`'s tile ends on: its tile, and where in it.
    pub fn beyond(block: &Block, way: u8, lx: u16, lz: u16) -> ((i16, i16), (u16, u16)) {
        let (ix, iz) = block.lattice(lx, lz);
        let (dx, dz) = WAYS[usize::from(way & 7)];
        tile_of(ix + dx, iz + dz)
    }
}

/// How far over or under a block's floor a body may be and stand in it,
/// metres. The floor is asked at the lattice point nearest the body, a
/// little way off, so on a slope the two differ by a hand. Where two floors
/// of one point both lie that near (two treads of a stair, a hand apart),
/// `locate` takes the nearer.
const LOCATE_WITHIN: f32 = 0.3;
/// The furthest `Routes::near` looks, whatever it is asked, metres.
const NEAR_MOST: f32 = 4.0;
/// How far over the top edge of a band a top is looked for (`top_of_band`):
/// whether one on the edge is of the band is then `band`'s own answer.
const BAND_EDGE: f32 = 1e-3;

/// How near a lattice point a top's edge is for the top to be a floor of the
/// point, metres (`top_at`).
const AT_THE_POINT: f32 = 0.005;

/// The highest standable top at the lattice point `(x, z)` that is no higher
/// than `most`: one that holds the point, or whose edge is within a few
/// millimetres of it.
///
/// A step that ends over a lattice point ends a hair off it, and where a
/// tread's edge lies along a line of the lattice the step ends on the tread
/// and the point itself is off it, by the last digit of a float. Asked of
/// the point alone, the tread was no floor there; a whole row of steps came
/// to no place, and the flood did not get from the head of the keep's last
/// stair onto its roof (2026-12-29).
pub(crate) fn top_at(terrain: &Terrain, x: f32, z: f32, most: f32) -> Option<f32> {
    terrain
        .obstacles()
        .top_under(P2::new(x, z), AT_THE_POINT, most)
}

/// The top a body stands on over `(x, z)` on the floor `band`: the highest
/// standable top there that is of that band and over the ground. `None`
/// where no top of the band holds the point. Two tops of one band at one
/// point are one floor, the higher (a body on the lower is on the higher by
/// its next step).
pub(crate) fn top_of_band(terrain: &Terrain, x: f32, z: f32, of: i16) -> Option<f32> {
    // From just over the band's upper edge downward: the first top that is
    // of the band. A top over the edge is the next band's, and is passed.
    let mut most = (f32::from(of) + 0.5) * FLOOR_APART + BAND_EDGE;
    for _ in 0..8 {
        let top = top_at(terrain, x, z, most)?;
        match band(top).cmp(&of) {
            std::cmp::Ordering::Equal => return (top > terrain.ground(x, z)).then_some(top),
            std::cmp::Ordering::Greater => most = top.next_down(),
            std::cmp::Ordering::Less => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lattice_is_laid_off_round_numbers_and_back() {
        for (ix, iz) in [(0, 0), (1, -1), (-9_871, 4_302), (10_000, -10_000)] {
            let (x, z) = point(ix, iz);
            assert_eq!(on(x, z), (ix, iz));
            // A body a third of a cell off is still nearest that point.
            assert_eq!(on(x + CELL * 0.33, z - CELL * 0.33), (ix, iz));
        }
        let (x, _) = point(5, 0);
        assert!((x - (1.0 + PHASE.0)).abs() < 1e-5);
    }

    /// A flat plate with standable boxes on it.
    fn plate(boxes: &[(f32, f32, f32, f32, f32)]) -> Terrain {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let prisms: Vec<Prism> = boxes
            .iter()
            .map(|&(x0, z0, x1, z1, top)| Prism {
                flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
                ..Prism::rect(x0, z0, x1, z1, 0.0, top)
            })
            .collect();
        Terrain::flat(8, 4.0, 0.0).with_obstacles(std::sync::Arc::new(
            Obstacles::from_prisms(&prisms).expect("good prisms"),
        ))
    }

    /// A place is a lattice point and a floor of it: the bare ground, or a
    /// top that holds the point or ends within a few millimetres of it. A
    /// step ends a hair off the point, and a tread whose edge lies along a
    /// line of the lattice is under the step's end and, by the last digit of
    /// a float, not under the point.
    #[test]
    fn a_floor_of_a_point_is_a_top_that_holds_it_or_ends_a_hair_from_it() {
        let (x, z) = point(10, 10);
        // On the bare ground, and a hair over it or under it.
        let bare = plate(&[]);
        assert_eq!(floor_at(&bare, x, z, 0.0), Some((0.0, Floor::Ground)));
        assert_eq!(floor_at(&bare, x, z, 0.004), Some((0.0, Floor::Ground)));
        assert_eq!(floor_at(&bare, x, z, -0.004), Some((0.0, Floor::Ground)));
        // In the air over it: no floor, no place.
        assert_eq!(floor_at(&bare, x, z, 0.3), None);
        // A box that holds the point.
        let held = plate(&[(x - 1.0, z - 1.0, x + 1.0, z + 1.0, 0.3)]);
        assert_eq!(
            floor_at(&held, x, z, 0.3),
            Some((0.3, Floor::Top(band(0.3))))
        );
        // Feet in the air over the box are on no floor: a top is theirs only
        // within a centimetre under them, as over them.
        assert_eq!(floor_at(&held, x, z, 0.32), None);
        assert_eq!(floor_at(&held, x, z, 0.9), None);
        // The ground inside it is no floor of the point: the feet of a body
        // there, come to it at the ground's height, rest on the box. So does
        // a step that ended on the ground a hair from the box's edge.
        assert_eq!(
            floor_at(&held, x, z, 0.0),
            Some((0.3, Floor::Top(band(0.3))))
        );
        let edge = plate(&[(x - 0.0005, z - 1.0, x + 1.0, z + 1.0, 0.3)]);
        assert_eq!(edge.support(x, z, 0.0, STEP_UP), 0.3);
        assert_eq!(edge.support(x - 0.001, z, 0.0, STEP_UP), 0.0);
        for y in [0.0, 0.004, 0.3] {
            assert_eq!(
                floor_at(&edge, x, z, y),
                Some((0.3, Floor::Top(band(0.3)))),
                "{y}"
            );
        }
        // A box more than a step high is no footing for feet on the ground:
        // the ground inside it is the ground's (whether a body can be there
        // is the step's to say and `make::stands`, not this).
        let high = plate(&[(x - 1.0, z - 1.0, x + 1.0, z + 1.0, STEP_UP + 0.1)]);
        assert_eq!(floor_at(&high, x, z, 0.0), Some((0.0, Floor::Ground)));
        // And the footing is asked once, from where the feet are: a second
        // box a step over the first is not climbed from the ground.
        let two = plate(&[
            (x - 1.0, z - 1.0, x + 1.0, z + 1.0, 0.4),
            (x - 1.0, z - 1.0, x + 1.0, z + 1.0, 0.8),
        ]);
        assert_eq!(
            floor_at(&two, x, z, 0.0),
            Some((0.4, Floor::Top(band(0.4))))
        );
        assert_eq!(
            floor_at(&two, x, z, 0.4),
            Some((0.8, Floor::Top(band(0.8))))
        );
        // A box that ends two millimetres short of the point: its top is a
        // floor of the point all the same, and so is the ground beside it.
        let short = plate(&[(x - 1.0, z - 1.0, x - 0.002, z + 1.0, 0.3)]);
        assert_eq!(
            floor_at(&short, x, z, 0.3),
            Some((0.3, Floor::Top(band(0.3))))
        );
        assert_eq!(floor_at(&short, x, z, 0.0), Some((0.0, Floor::Ground)));
        // One that ends a centimetre short is not under the point.
        let far = plate(&[(x - 1.0, z - 1.0, x - 0.01, z + 1.0, 0.3)]);
        assert_eq!(floor_at(&far, x, z, 0.3), None);
        assert_eq!(top_of_band(&far, x, z, band(0.3)), None);
    }

    /// Feet that rest on a top are on a floor of the point, whatever lies a
    /// centimetre over them. Five metres up, a top exactly a centimetre over
    /// the feet is no higher than "the feet and a centimetre" as a float adds
    /// them, and further over the feet than a centimetre as a float takes
    /// them apart. Asked both ways, such a top was the one looked at and then
    /// not taken, and the feet were on no floor: the fifth read of
    /// 2026-12-29.
    #[test]
    fn feet_on_a_top_are_on_a_floor_whatever_lies_a_centimetre_over_them() {
        let (x, z) = point(10, 10);
        for (low, high, near) in [
            (5.0f32, 5.01f32, true),
            (6.0, 6.01, true),
            (0.3, 0.31, true),
            (2.0, 2.01, true),
            (5.0, 5.08, false),
        ] {
            // Whether the mat is within a centimetre of the floor under it,
            // as a float adds the two.
            assert_eq!(high <= low + ARRIVES_WITHIN, near, "{low} and {high}");
            // A floor that holds the point, and a mat on it that ends two
            // millimetres short of the point, or holds it.
            for mat_ends in [x - 0.002, x + 1.0] {
                let t = plate(&[
                    (x - 1.0, z - 1.0, x + 1.0, z + 1.0, low),
                    (x - 1.0, z - 1.0, mat_ends, z + 1.0, high),
                ]);
                let what = format!("a mat at {high} on a floor at {low}, to {mat_ends}");
                // Feet at the floor's height, beside the mat or a hair off
                // its edge: on the mat's floor where the mat is within a
                // centimetre or holds the point (the feet of a body there
                // rest on it), and on the floor's own where it is neither.
                // Never on none.
                let on = floor_at(&t, x, z, low).unwrap_or_else(|| panic!("{what}: no floor"));
                let floor = if near || mat_ends > x { high } else { low };
                assert_eq!(on, (floor, Floor::Top(band(floor))), "{what}");
                // And feet on the mat are on the mat.
                assert_eq!(
                    floor_at(&t, x, z, high),
                    Some((high, Floor::Top(band(high)))),
                    "{what}"
                );
            }
        }
        // The case that was no floor is among those: the sum rounds up to
        // the mat's height, and the difference comes out over a centimetre.
        let (low, high) = (5.0f32, 5.01f32);
        assert!(low + ARRIVES_WITHIN >= high && high - low > ARRIVES_WITHIN);
    }

    /// A hair is not added to a hair. Feet a few millimetres under a top that
    /// holds the point are on that top, and a top beside it that is more than
    /// a centimetre over them is not their floor, though it is within a
    /// centimetre of the top they rest on. (The lift onto the footing is for
    /// a kerb more than a hair over the feet. Lifted onto any footing over
    /// them, the feet were asked their centimetre again from where they had
    /// been lifted to, two in all, and came out on the higher top's floor: a
    /// planted fault no test caught, 2026-12-29.)
    #[test]
    fn a_hair_over_the_feet_is_not_added_to_a_hair() {
        let (x, z) = point(10, 10);
        // The feet; a top that holds the point, 4 mm over them; and a top
        // 12 mm over them that ends 2 mm short of the point. The two tops
        // are of different floors (a band's edge lies between them).
        let (feet, holds, beside) = (5.020f32, 5.024f32, 5.032f32);
        assert_ne!(band(holds), band(beside));
        assert!(beside > feet + ARRIVES_WITHIN && beside <= holds + ARRIVES_WITHIN);
        let t = plate(&[
            (x - 1.0, z - 1.0, x + 1.0, z + 1.0, holds),
            (x - 1.0, z - 1.0, x - 0.002, z + 1.0, beside),
        ]);
        assert_eq!(
            floor_at(&t, x, z, feet),
            Some((holds, Floor::Top(band(holds))))
        );
        // The top beside is one the point has: feet that stand at the height
        // of the top that holds the point are within a centimetre of it, and
        // on it.
        assert_eq!(
            floor_at(&t, x, z, holds),
            Some((beside, Floor::Top(band(beside))))
        );
    }

    /// Where the tread below runs on under the tread above, both are tops at
    /// the point, each of its own band. The feet of a body there rest on the
    /// upper, come to it from the lower or not; where the upper's edge ends a
    /// hair from the point, a body stands on either, and they are two floors
    /// of the point, each at its own height. And a top on the very edge
    /// between two bands is of one of them, the same one whichever way it is
    /// asked.
    #[test]
    fn two_treads_at_one_spot_are_two_floors() {
        let (x, z) = point(10, 10);
        let stair = plate(&[
            (x - 1.0, z - 1.0, x + 1.0, z + 1.0, 0.30),
            (x - 0.5, z - 1.0, x + 1.0, z + 1.0, 0.46),
        ]);
        let (lower, upper) = (band(0.30), band(0.46));
        assert_ne!(lower, upper);
        for y in [0.30, 0.46] {
            assert_eq!(
                floor_at(&stair, x, z, y),
                Some((0.46, Floor::Top(upper))),
                "{y}"
            );
        }
        assert_eq!(top_of_band(&stair, x, z, lower), Some(0.30));
        assert_eq!(top_of_band(&stair, x, z, upper), Some(0.46));
        assert_eq!(top_of_band(&stair, x, z, upper + 1), None);
        // The upper tread ending two millimetres short of the point: a step
        // that ended on the lower is on the lower, one that ended on the
        // upper is on the upper.
        let beside = plate(&[
            (x - 1.0, z - 1.0, x + 1.0, z + 1.0, 0.30),
            (x - 1.0, z - 1.0, x - 0.002, z + 1.0, 0.46),
        ]);
        assert_eq!(
            floor_at(&beside, x, z, 0.30),
            Some((0.30, Floor::Top(lower)))
        );
        assert_eq!(
            floor_at(&beside, x, z, 0.46),
            Some((0.46, Floor::Top(upper)))
        );
        // A top a hair over a band's upper edge is the next band's, and is
        // passed on the way down to the one that is of the band.
        let close = plate(&[
            (x - 1.0, z - 1.0, x + 1.0, z + 1.0, 0.12),
            (x - 0.5, z - 1.0, x + 1.0, z + 1.0, 0.1255),
        ]);
        assert_eq!((band(0.12), band(0.1255)), (2, 3));
        assert_eq!(top_of_band(&close, x, z, 2), Some(0.12));
        assert_eq!(top_of_band(&close, x, z, 3), Some(0.1255));
        // Two tops of one band are one floor, the higher: a step that came
        // to rest on the lower is at the place of the higher.
        let pile = plate(&[
            (x - 1.0, z - 1.0, x + 1.0, z + 1.0, 0.30),
            (x - 0.5, z - 1.0, x + 1.0, z + 1.0, 0.32),
        ]);
        assert_eq!(band(0.30), band(0.32));
        for y in [0.30, 0.32] {
            assert_eq!(
                floor_at(&pile, x, z, y),
                Some((0.32, Floor::Top(band(0.32)))),
                "{y}"
            );
        }
        // A top that does not come up out of the ground is no floor: a
        // body there stands on the ground.
        let buried = {
            use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
            let slab = Prism {
                flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
                ..Prism::rect(x - 1.0, z - 1.0, x + 1.0, z + 1.0, -1.0, -0.02)
            };
            Terrain::flat(8, 4.0, 0.0).with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(&[slab]).expect("a good prism"),
            ))
        };
        assert_eq!(top_at(&buried, x, z, 1.0), Some(-0.02));
        assert_eq!(top_of_band(&buried, x, z, band(-0.02)), None);
        assert_eq!(floor_at(&buried, x, z, 0.0), Some((0.0, Floor::Ground)));
        // Tops on a band's edge, and a hair to either side of it.
        for top in [
            0.125f32,
            0.125f32.next_down(),
            0.125f32.next_up(),
            0.175,
            2.375,
        ] {
            let edge = plate(&[(x - 1.0, z - 1.0, x + 1.0, z + 1.0, top)]);
            assert_eq!(top_of_band(&edge, x, z, band(top)), Some(top), "{top}");
            assert_eq!(
                floor_at(&edge, x, z, top),
                Some((top, Floor::Top(band(top))))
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

    /// Two blocks side by side in one tile and a third in the tile to the
    /// east, each stepping to the next and back along the border they share.
    fn three() -> (Vec<Block>, Vec<Vec<Way>>) {
        let last = (TILE - 1) as u16;
        let blocks = vec![
            ground_block((0, 0), 300, 0, 309, 1),
            ground_block((0, 0), 310, 0, last, 1),
            ground_block((1, 0), 0, 0, 5, 1),
        ];
        let way = |to: u32, way: u8, from: (u16, u16)| Way {
            to,
            way,
            from,
            len: 2,
        };
        let ways = vec![
            vec![way(1, 0, (309, 0))],
            vec![way(0, 1, (310, 0)), way(2, 0, (last, 0))],
            vec![way(1, 1, (0, 0))],
        ];
        (blocks, ways)
    }

    /// A map read from a file is held to this before anything reads it: one
    /// that breaks any of it is refused.
    #[test]
    fn a_map_that_does_not_hold_together_is_refused() {
        let (blocks, ways) = three();
        let sound = Routes::from_parts(blocks.clone(), ways.clone());
        assert_eq!(sound.check(), Ok(()));
        assert_eq!(
            (sound.block_count(), sound.way_count(), sound.tile_count()),
            (3, 4, 2)
        );
        let refused = |blocks: Vec<Block>, ways: Vec<Vec<Way>>, what: &str| {
            assert!(Routes::from_parts(blocks, ways).check().is_err(), "{what}");
        };
        let with_block = |i: usize, change: &dyn Fn(&mut Block)| {
            let mut changed = blocks.clone();
            change(&mut changed[i]);
            changed
        };
        let with_way = |i: usize, change: &dyn Fn(&mut Way)| {
            let mut changed = ways.clone();
            change(&mut changed[i][0]);
            changed
        };
        // Blocks.
        refused(
            with_block(0, &|b| b.x1 = 299),
            ways.clone(),
            "a block inside out",
        );
        refused(
            with_block(0, &|b| b.z1 = TILE as u16),
            ways.clone(),
            "a block past its tile",
        );
        refused(
            with_block(1, &|b| b.x1 = TILE as u16),
            ways.clone(),
            "a block past its tile",
        );
        refused(
            with_block(0, &|b| b.band = 5),
            ways.clone(),
            "on the ground and on a floor",
        );
        refused(
            with_block(0, &|b| b.doors = [NO_DOOR, 3]),
            ways.clone(),
            "a second door only",
        );
        refused(
            with_block(0, &|b| b.tile = (2, 0)),
            ways.clone(),
            "out of tile order",
        );
        refused(
            with_block(2, &|b| b.tile = (1, -1)),
            ways.clone(),
            "out of tile order",
        );
        // A tile at either end of the range has no number: a step out of it
        // would come round to the tile at the other end, four thousand
        // kilometres away, and be taken for a step into the tile beside it.
        for tile in [(i16::MAX, 0), (i16::MIN, 0), (0, i16::MAX), (0, i16::MIN)] {
            let lone = vec![ground_block(tile, 0, 0, 5, 5)];
            assert!(
                Routes::from_parts(lone, vec![Vec::new()]).check().is_err(),
                "a block in tile {tile:?}"
            );
        }
        let lone = vec![ground_block((i16::MAX - 1, i16::MIN + 1), 0, 0, 5, 5)];
        assert_eq!(Routes::from_parts(lone, vec![Vec::new()]).check(), Ok(()));
        // Ways out.
        refused(blocks.clone(), with_way(0, &|w| w.to = 7), "to no block");
        refused(
            blocks.clone(),
            with_way(0, &|w| w.to = 0),
            "to its own block",
        );
        refused(blocks.clone(), with_way(0, &|w| w.len = 0), "no steps");
        refused(
            blocks.clone(),
            with_way(0, &|w| w.way = 9),
            "no way of the eight",
        );
        refused(
            blocks.clone(),
            with_way(0, &|w| w.from = (305, 0)),
            "not from the border",
        );
        refused(
            blocks.clone(),
            with_way(0, &|w| w.from = (309, 1)),
            "runs on past the block",
        );
        refused(
            blocks.clone(),
            with_way(0, &|w| w.len = 3),
            "runs on past the block",
        );
        refused(
            blocks.clone(),
            with_way(0, &|w| w.from = (309, 5)),
            "from no place of it",
        );
        refused(
            blocks.clone(),
            with_way(0, &|w| w.to = 2),
            "into another block than it names",
        );
        refused(
            blocks.clone(),
            with_way(0, &|w| (w.way, w.from, w.len) = (2, (300, 1), 2)),
            "into no block at all",
        );
        refused(
            blocks.clone(),
            with_way(0, &|w| (w.way, w.from, w.len) = (5, (309, 0), 2)),
            "a corner way of two steps",
        );
        refused(
            blocks.clone(),
            with_way(2, &|w| w.to = 0),
            "into another tile's block",
        );
        // A corner way is one step from any place of its block into the
        // block it names.
        let mut cornered = ways.clone();
        cornered[0].push(Way {
            to: 1,
            way: 4,
            from: (309, 0),
            len: 1,
        });
        assert_eq!(
            Routes::from_parts(blocks.clone(), cornered.clone()).check(),
            Ok(())
        );

        // Each rule by itself: a map that breaks that one and no other. (The
        // maps above break two at a time, most of them, and a rule taken out
        // was not missed: the planted faults of 2026-12-29.)
        // A block inside out, with no way out for another rule to catch.
        for inside_out in [
            ground_block((0, 0), 5, 0, 3, 1),
            ground_block((0, 0), 5, 4, 9, 1),
        ] {
            refused(vec![inside_out], vec![Vec::new()], "inside out, alone");
        }
        // Two blocks out of tile order, with none.
        refused(
            vec![
                ground_block((1, 0), 0, 0, 5, 1),
                ground_block((0, 0), 0, 0, 5, 1),
            ],
            vec![Vec::new(), Vec::new()],
            "out of tile order, alone",
        );
        // A corner step from a place inside a block to another of its own.
        refused(
            blocks.clone(),
            with_way(0, &|w| (w.to, w.way, w.from, w.len) = (0, 4, (300, 0), 1)),
            "a corner way into its own block",
        );
        // A ninth way, which read as one of the eight is the step west that
        // does lead from the second block into the first.
        let mut ninth = ways.clone();
        ninth[1][0] = Way {
            to: 0,
            way: 9,
            from: (310, 0),
            len: 1,
        };
        refused(blocks.clone(), ninth, "a ninth way");
        // Steps from beside a block, on the line of its border, into a block
        // that does hold where they end.
        let tall = vec![
            ground_block((0, 0), 0, 0, 4, 1),
            ground_block((0, 0), 5, 0, 9, 3),
        ];
        let east = |z: u16| {
            vec![
                vec![Way {
                    to: 1,
                    way: 0,
                    from: (4, z),
                    len: 2,
                }],
                Vec::new(),
            ]
        };
        assert_eq!(Routes::from_parts(tall.clone(), east(0)).check(), Ok(()));
        refused(tall, east(2), "from no place of the block");
        // Steps from the middle of a block into one that lies over it (which
        // only the walk looks for, `make::laid_over`).
        let over = vec![
            ground_block((0, 0), 0, 0, 4, 1),
            ground_block((0, 0), 2, 0, 9, 1),
        ];
        let from_x = |x: u16| {
            vec![
                vec![Way {
                    to: 1,
                    way: 0,
                    from: (x, 0),
                    len: 2,
                }],
                Vec::new(),
            ]
        };
        assert_eq!(Routes::from_parts(over.clone(), from_x(4)).check(), Ok(()));
        refused(over, from_x(2), "not from the border");
        // A corner way of two steps, the first of them a step that is taken.
        let mut two_steps = cornered;
        if let Some(corner) = two_steps[0].iter_mut().find(|w| w.way == 4) {
            corner.len = 2;
        }
        refused(blocks.clone(), two_steps, "a corner way of two steps");
        // Into a block of another tile that holds the very place, in its own
        // tile, that the step ends on in the tile it does lead into.
        let mut four = blocks.clone();
        four.push(ground_block((0, 1), 310, 0, (TILE - 1) as u16, 1));
        let mut astray = ways.clone();
        astray.push(Vec::new());
        assert_eq!(
            Routes::from_parts(four.clone(), astray.clone()).check(),
            Ok(())
        );
        astray[2][0].to = 3;
        refused(
            four,
            astray,
            "into another tile's block that holds the place",
        );
        // A way whose first step leads into the block it names and whose
        // last does not: the block it names is shorter than the run.
        refused(
            vec![
                ground_block((0, 0), 0, 0, 4, 3),
                ground_block((0, 0), 5, 0, 9, 1),
            ],
            vec![
                vec![Way {
                    to: 1,
                    way: 0,
                    from: (4, 0),
                    len: 4,
                }],
                Vec::new(),
            ],
            "its last step leads past the block it names",
        );
        // A way whose last step is taken from past its own block's end, into
        // a block that does hold where it ends.
        refused(
            vec![
                ground_block((0, 0), 0, 0, 4, 1),
                ground_block((0, 0), 5, 0, 9, 3),
            ],
            vec![
                vec![Way {
                    to: 1,
                    way: 0,
                    from: (4, 1),
                    len: 2,
                }],
                Vec::new(),
            ],
            "its last step is from no place of the block",
        );
        // A block past its tile's east side, with no way out.
        refused(
            vec![ground_block((0, 0), 5, 0, TILE as u16, 1)],
            vec![Vec::new()],
            "past its tile along x, alone",
        );
        // Whatever order its ways were handed over in, it is the same map.
        let mut shuffled = ways.clone();
        shuffled[1].reverse();
        assert_eq!(Routes::from_parts(blocks, shuffled), sound);
    }

    #[test]
    fn a_lattice_point_lies_in_one_tile() {
        assert_eq!(tile_of(0, 0), ((0, 0), (0, 0)));
        assert_eq!(tile_of(TILE - 1, TILE), ((0, 1), ((TILE - 1) as u16, 0)));
        assert_eq!(tile_of(-1, -TILE), ((-1, -1), ((TILE - 1) as u16, 0)));
        assert_eq!(tile_of(-TILE - 1, 5), ((-2, 0), ((TILE - 1) as u16, 5)));
        // The tiles that have a number, to the last of them each way.
        let last = i32::from(i16::MAX) * TILE + TILE - 1;
        let first = i32::from(i16::MIN) * TILE;
        assert!(has_a_tile(last, first) && has_a_tile(0, 0));
        assert!(!has_a_tile(last + 1, 0) && !has_a_tile(0, first - 1));
        assert_eq!(tile_of(last, first).0, (i16::MAX, i16::MIN));
        // One of its steps is taken from a place, or it is not.
        let run = Way {
            to: 1,
            way: 0,
            from: (9, 4),
            len: 3,
        };
        assert!(run.takes(9, 4) && run.takes(9, 6));
        assert!(!run.takes(9, 3) && !run.takes(9, 7) && !run.takes(8, 5));
        let along_x = Way { way: 3, ..run };
        assert!(along_x.takes(11, 4) && !along_x.takes(12, 4) && !along_x.takes(9, 5));
        let corner = Way {
            way: 6,
            len: 1,
            ..run
        };
        assert!(corner.takes(9, 4) && !corner.takes(9, 5));
    }

    fn anywhere(_: f32, _: f32) -> bool {
        true
    }

    fn quiet(_: &str) {}

    fn spot(x: f32, y: f32, z: f32) -> Vec3f {
        Vec3f { x, y, z }
    }

    /// Only a spot of the plate has a place. Far enough out, the tile a spot
    /// lies in has no number: read as one, the number came round, and a body
    /// four thousand kilometres east of the plate was found standing in a
    /// block on it; further out still, the search round it overflowed.
    #[test]
    fn a_spot_off_the_plate_is_nowhere_on_the_map() {
        let t = plate(&[]);
        let (routes, _) = make::make(&t, &anywhere, None, 2, &quiet);
        let home = routes.locate(&t, spot(8.0, 0.0, 8.0));
        assert!(home.is_some());
        assert_eq!(routes.stepped_to(&t, spot(8.07, 0.0, 8.03)), home);
        assert!(routes.near(&t, spot(8.0, 0.0, 8.0), 1.0).is_some());
        // The tile numbers come round every 65,536 tiles.
        let round = 65_536.0 * TILE as f32 * CELL;
        for far in [
            spot(8.0 + round, 0.0, 8.0),
            spot(8.0, 0.0, 8.0 - round),
            spot(17.0, 0.0, 8.0),
            spot(1e30, 0.0, 8.0),
            spot(8.0, 0.0, -1e30),
            spot(f32::MAX, 0.0, f32::MAX),
            spot(f32::NAN, 0.0, 8.0),
            spot(8.0, 0.0, f32::NAN),
            spot(8.0, f32::INFINITY, 8.0),
            spot(8.0, f32::NEG_INFINITY, 8.0),
            // A height that is no number, over a spot of the plate: nothing
            // is higher or lower than it, so every place would have counted.
            spot(8.0, f32::NAN, 8.0),
        ] {
            assert_eq!(routes.locate(&t, far), None, "{far:?}");
            assert_eq!(routes.stepped_to(&t, far), None, "{far:?}");
            assert!(routes.near(&t, far, 2.0).is_none(), "{far:?}");
            assert!(routes.near(&t, far, f32::MAX).is_none(), "{far:?}");
        }
        assert!(routes.near(&t, spot(8.0, 0.0, 8.0), f32::NAN).is_none());
        assert!(routes.near(&t, spot(8.0, 0.0, 8.0), -1.0).is_none());
    }

    /// The nearest place is found up or down a hillside. A wall runs along
    /// the hillside; a body in the middle of it has no place within reach but
    /// those above the wall and below it, each well over a hand's height off
    /// its own.
    #[test]
    fn the_nearest_place_is_found_up_a_hillside() {
        use crate::world::obstacles::{Obstacles, Prism};
        // Rising three in two along x: steep, and walked.
        let heights: Vec<f32> = (0..=8)
            .flat_map(|_| (0..=8).map(|ix| 30.0 + 1.5 * (-16.0 + 4.0 * ix as f32)))
            .collect();
        let hill = Terrain::from_heights(8, 4.0, [0.0; 3], 0.0, heights).expect("a ground");
        // A wall along the hill, a metre and a half thick up and down it.
        let wall = Prism::rect(-0.75, -12.0, 0.75, 12.0, 0.0, 80.0);
        let t = hill.with_obstacles(std::sync::Arc::new(
            Obstacles::from_prisms(&[wall]).expect("a good prism"),
        ));
        let (routes, _) = make::make(&t, &anywhere, None, 2, &quiet);
        let (x, z) = point(0, 0);
        let here = spot(x, t.ground(x, z), z);
        assert_eq!(routes.locate(&t, here), None, "in the wall");
        let (block, at) = routes.near(&t, here, 2.0).expect("a place beside the wall");
        let across = ((at.x - here.x).powi(2) + (at.z - here.z).powi(2)).sqrt();
        assert!(across < 1.5, "{at:?} is {across} m off");
        assert!(
            (at.y - here.y).abs() > LOCATE_WITHIN * 3.0,
            "and well up or down the hill from it: {at:?}"
        );
        assert_eq!(routes.locate(&t, at), Some(block));
        // The floor a body stands on is nearer than one over its head or
        // under its feet: a stair up to a deck, with the ground walked under
        // it. Under the deck the place found is the ground's, and on it the
        // deck's.
        let slab = |x0: f32, x1: f32, base: f32, top: f32| Prism {
            flags: crate::world::obstacles::FLAG_WALK
                | crate::world::obstacles::FLAG_SIGHT
                | crate::world::obstacles::FLAG_STAND,
            ..Prism::rect(x0, -1.0, x1, 1.0, base, top)
        };
        let mut prisms: Vec<Prism> = (0..6)
            .map(|k| {
                let x = -8.6 + 0.6 * k as f32;
                slab(x, x + 0.6, 0.0, 0.4 * (k + 1) as f32)
            })
            .collect();
        prisms.push(slab(-5.0, 6.0, 2.2, 2.4));
        let t = Terrain::flat(8, 4.0, 0.0).with_obstacles(std::sync::Arc::new(
            Obstacles::from_prisms(&prisms).expect("good prisms"),
        ));
        let (routes, _) = make::make(&t, &anywhere, None, 2, &quiet);
        let (under, at) = routes
            .near(&t, spot(3.0, 0.0, 0.5), 2.0)
            .expect("under the deck");
        assert!(at.y.abs() < 0.01, "{at:?}");
        let (on_it, at) = routes
            .near(&t, spot(3.0, 2.4, 0.5), 2.0)
            .expect("on the deck");
        assert!((at.y - 2.4).abs() < 0.01 && on_it != under, "{at:?}");
        // The nearest in three dimensions, not over the ground alone. A
        // block a metre high stands beside the deck and under it (a wall to
        // a body on the ground, and nothing to one on the deck); a body in
        // it at the ground's level is nearer the deck's edge over the ground
        // (1.4 m) than any place of the ground (1.8 m), and nearer the
        // ground's place for all that, the deck being a storey up.
        prisms.push(Prism {
            flags: crate::world::obstacles::FLAG_WALK
                | crate::world::obstacles::FLAG_SIGHT
                | crate::world::obstacles::FLAG_STAND,
            ..Prism::rect(-1.2, -1.5, 1.34, 3.4, 0.0, 1.0)
        });
        let t = Terrain::flat(8, 4.0, 0.0).with_obstacles(std::sync::Arc::new(
            Obstacles::from_prisms(&prisms).expect("good prisms"),
        ));
        let (routes, _) = make::make(&t, &anywhere, None, 2, &quiet);
        let here = spot(0.07, 0.0, 2.03);
        assert_eq!(routes.locate(&t, here), None, "in the block");
        assert!(
            routes.locate(&t, spot(0.07, 2.4, 0.63)).is_some(),
            "the deck's edge is a place"
        );
        let (_, at) = routes.near(&t, here, 3.0).expect("a place of the ground");
        let across = ((at.x - here.x).powi(2) + (at.z - here.z).powi(2)).sqrt();
        assert!(at.y.abs() < 0.01 && across > 1.5, "{at:?}, {across} m off");
    }

    /// `near` looks no further than `NEAR_MOST`, whatever it is asked, and
    /// what it finds is within that of the body. Two walls that cross leave
    /// the nearest places in the four corners between them, further off than
    /// that: asked for ten metres, it once answered with one of those.
    #[test]
    fn near_looks_no_further_than_it_says() {
        use crate::world::obstacles::{Obstacles, Prism};
        let cross = [
            Prism::rect(-3.5, -14.0, 3.5, 14.0, 0.0, 3.0),
            Prism::rect(-14.0, -3.5, 14.0, 3.5, 0.0, 3.0),
        ];
        let t = Terrain::flat(8, 4.0, 0.0).with_obstacles(std::sync::Arc::new(
            Obstacles::from_prisms(&cross).expect("good prisms"),
        ));
        let (routes, _) = make::make(&t, &anywhere, None, 2, &quiet);
        let middle = spot(0.07, 0.0, 0.03);
        // The nearest place is in a corner, some 5.7 m off.
        let corner = routes.locate(&t, spot(4.07, 0.0, 4.03));
        assert!(corner.is_some(), "a place in the corner between the walls");
        assert_eq!(routes.locate(&t, spot(3.87, 0.0, 4.03)), None);
        assert!(routes.near(&t, middle, 10.0).is_none());
        assert!(routes.near(&t, middle, NEAR_MOST).is_none());
        // From nearer the corner it is found, asked for as much.
        let (block, at) = routes
            .near(&t, spot(2.0, 0.0, 2.0), 10.0)
            .expect("within reach of the corner");
        assert_eq!(Some(block), corner);
        assert!((at.x - 4.07).abs() < 1e-3 && (at.z - 4.03).abs() < 1e-3);
    }

    /// A place counts only when it is no further under the body, or over it,
    /// than the steepest ground a foot takes rises in the distance to it: a
    /// body in the air three metres over an open plate has no place within a
    /// metre, and one a hand over it has.
    #[test]
    fn near_finds_no_place_far_over_or_under_the_body() {
        let t = plate(&[]);
        let (routes, _) = make::make(&t, &anywhere, None, 2, &quiet);
        assert!(routes.near(&t, spot(8.0, 0.2, 8.0), 1.0).is_some());
        assert!(routes.near(&t, spot(8.0, 3.0, 8.0), 1.0).is_none());
        assert!(routes.near(&t, spot(8.0, -3.0, 8.0), 1.0).is_none());
        // Four metres off over the ground, a place may be some seven metres
        // up or down from the body and no more.
        assert!(routes.near(&t, spot(8.0, 3.0, 8.0), NEAR_MOST).is_some());
        assert!(routes.near(&t, spot(8.0, 9.0, 8.0), NEAR_MOST).is_none());
    }

    /// The nearest place may lie in another tile than the body does: all the
    /// tiles its reach touches are looked in (four, where four meet).
    #[test]
    fn near_looks_in_every_tile_its_reach_touches() {
        use crate::world::obstacles::{Obstacles, Prism};
        let with = |solids: &[Prism]| {
            let t = Terrain::flat(8, 4.0, 0.0).with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(solids).expect("good prisms"),
            ));
            let (routes, _) = make::make(&t, &anywhere, None, 2, &quiet);
            (t, routes)
        };
        let found_in = |t: &Terrain, routes: &Routes, body: Vec3f, tile: (i16, i16)| {
            let (ix, iz) = on(body.x, body.z);
            assert_eq!(tile_of(ix, iz).0, (0, 0), "{body:?} lies in tile (0, 0)");
            assert_eq!(routes.locate(t, body), None, "{body:?} is in a solid");
            let (block, at) = routes.near(t, body, 3.0).expect("a place beside it");
            assert_eq!(routes.block(block).map(|b| b.tile), Some(tile), "{at:?}");
            assert_eq!(routes.locate(t, at), Some(block));
        };
        // A solid over the quarter of the plate that is tile (0, 0), and a
        // little way into the three round it: the nearest place is in the
        // tile to the west, or the one to the north.
        let (t, routes) = with(&[Prism::rect(-0.5, -0.5, 14.0, 14.0, 0.0, 3.0)]);
        found_in(&t, &routes, spot(0.3, 0.0, 6.0), (-1, 0));
        found_in(&t, &routes, spot(6.0, 0.0, 0.3), (0, -1));
        // Solid everywhere but the quarter across the corner.
        let (t, routes) = with(&[
            Prism::rect(-0.5, -15.0, 15.0, 15.0, 0.0, 3.0),
            Prism::rect(-15.0, -0.5, 15.0, 15.0, 0.0, 3.0),
        ]);
        found_in(&t, &routes, spot(0.2, 0.0, 0.2), (-1, -1));
    }

    /// The box `near` looks in is laid in each tile's own numbers, whichever
    /// side of the plate's middle the tile lies: blocks in the four tiles
    /// that meet at a corner, far out in each quarter of a wide plate and at
    /// its middle, and bodies all round each corner answered as a search of
    /// every place answers. (Every other ground here lies in the four tiles
    /// round the middle, where a tile's first lattice point is 0 or less. A
    /// box whose west side was laid in the plate's numbers lost nothing
    /// there, and east of the middle, half the zone, it found no place at
    /// all: planted 2026-12-29, and no test said so.)
    #[test]
    fn near_lays_its_box_in_each_tiles_own_numbers_wherever_the_tile_lies() {
        use crate::world::terrain::{SLOPE_LIMIT_DEG, SLOPE_SLACK};
        // Sixty-four cells of 8 m: eight tiles across, four either side.
        let t = Terrain::flat(64, 8.0, 0.0);
        let last = (TILE - 1) as u16;
        let steepest = SLOPE_LIMIT_DEG.to_radians().tan() * (1.0 + SLOPE_SLACK);
        // The corner where the tiles (cx - 1, cz - 1) to (cx, cz) meet.
        for (cx, cz) in [(2i16, 2i16), (-1, 2), (2, -1), (-1, -1), (0, 0), (3, -2)] {
            // One block in each of the four, in tile order, no two alike and
            // none reaching the corner itself along both sides.
            let blocks = vec![
                ground_block((cx - 1, cz - 1), last - 14, last - 9, last - 1, last),
                ground_block((cx, cz - 1), 0, last - 12, 11, last - 2),
                ground_block((cx - 1, cz), last - 10, 1, last, 13),
                ground_block((cx, cz), 2, 0, 12, 10),
            ];
            let tiles: Vec<(i16, i16)> = blocks.iter().map(|b| b.tile).collect();
            let routes = Routes::from_parts(blocks, vec![Vec::new(); 4]);
            let mut all: Vec<(u32, i32, i32, Vec3f)> = Vec::new();
            for (i, b) in routes.blocks().iter().enumerate() {
                for lz in b.z0..=b.z1 {
                    for lx in b.x0..=b.x1 {
                        let (ix, iz) = b.lattice(lx, lz);
                        all.push((i as u32, ix, iz, routes.place_at(&t, b, lx, lz)));
                    }
                }
            }
            let search = |pos: Vec3f, within: f32| {
                let within = within.min(NEAR_MOST);
                let mut best: Option<((f32, i32, i32, u32), Vec3f)> = None;
                for &(block, ix, iz, at) in &all {
                    let off = ((at.x - pos.x).powi(2) + (at.z - pos.z).powi(2)).sqrt();
                    let up = (pos.y - at.y).abs();
                    if !(off <= within) || up > LOCATE_WITHIN + off * steepest {
                        continue;
                    }
                    let this = (off * off + up * up, iz, ix, block);
                    if best.is_none_or(|(nearest, _)| this < nearest) {
                        best = Some((this, at));
                    }
                }
                best.map(|((_, _, _, block), at)| (block, at.x, at.y, at.z))
            };
            let (mid_x, mid_z) = point(i32::from(cx) * TILE, i32::from(cz) * TILE);
            let (mut asked, mut answered) = (0, 0);
            let mut found_in: Vec<(i16, i16)> = Vec::new();
            for kx in -12..=12 {
                for kz in -12..=12 {
                    for y in [0.0, 0.2] {
                        let body = spot(mid_x + 0.37 * kx as f32, y, mid_z + 0.31 * kz as f32);
                        for within in [0.0, 0.3, 1.1, NEAR_MOST] {
                            asked += 1;
                            let found = routes
                                .near(&t, body, within)
                                .map(|(block, at)| (block, at.x, at.y, at.z));
                            assert_eq!(
                                found,
                                search(body, within),
                                "round the corner of tile ({cx}, {cz}): {body:?} within {within}"
                            );
                            if let Some((block, ..)) = found {
                                answered += 1;
                                let tile = tiles[block as usize];
                                if !found_in.contains(&tile) {
                                    found_in.push(tile);
                                }
                            }
                        }
                    }
                }
            }
            assert!(
                answered > asked / 3,
                "round the corner of tile ({cx}, {cz}): {answered} of {asked} answered"
            );
            assert_eq!(
                found_in.len(),
                4,
                "round the corner of tile ({cx}, {cz}): places found in {found_in:?} only"
            );
        }
    }

    /// `near` against a search of every place of the map one by one: the
    /// same place, from bodies all over a ground with a stair, a deck over
    /// the corner where four tiles meet, a pillar and a wall, at every reach.
    /// And of two places equally near, the one in the lower row, then the
    /// lower column, whichever block comes first in the map: a body half way
    /// between two columns that lie in two blocks, the further column's block
    /// the first of the two. (The box of lattice points it looks in, and
    /// which of two places equally near it answers, were held by no test
    /// until the third read of 2026-12-29.)
    #[test]
    fn near_answers_as_a_search_of_every_place_does() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        use crate::world::terrain::{SLOPE_LIMIT_DEG, SLOPE_SLACK};
        // Two columns of the lattice with a spot exactly half way between
        // them (not every pair has one, by the last digit of a float).
        let column = (40..70)
            .find(|c| {
                let (a, b) = (point(*c, 0).0, point(*c + 1, 0).0);
                let mid = (a + b) * 0.5;
                b - mid == mid - a
            })
            .expect("two columns with a float half way between them");
        let (west, east) = (point(column, 0).0, point(column + 1, 0).0);
        let slab = |x0: f32, x1: f32, base: f32, top: f32| Prism {
            flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
            ..Prism::rect(x0, -1.0, x1, 1.0, base, top)
        };
        // A stair up to a deck that lies over the corner where four tiles
        // meet, with the ground walked under it.
        let mut prisms: Vec<Prism> = (0..6)
            .map(|k| {
                let x = -8.6 + 0.6 * k as f32;
                slab(x, x + 0.6, 0.0, 0.4 * (k + 1) as f32)
            })
            .collect();
        prisms.push(slab(-5.0, 6.0, 2.2, 2.4));
        // A pillar. And a wall down the first rows of tile (0, 0) that ends
        // at z = 6: beside it the column `column` is shut and the next one
        // is free; below its end both are free, `column` in a block cut
        // after the one east of the wall.
        prisms.push(Prism::rect(-6.0, 5.0, -4.5, 6.5, 0.0, 3.0));
        prisms.push(Prism::rect(east - 0.65, -0.5, east - 0.45, 6.0, 0.0, 3.0));
        let t = Terrain::flat(8, 4.0, 0.0).with_obstacles(std::sync::Arc::new(
            Obstacles::from_prisms(&prisms).expect("good prisms"),
        ));
        let (routes, _) = make::make(&t, &anywhere, None, 2, &quiet);
        // Every place of the map: its block, its lattice point, where it is.
        let mut all: Vec<(u32, i32, i32, Vec3f)> = Vec::new();
        for (i, b) in routes.blocks().iter().enumerate() {
            for lz in b.z0..=b.z1 {
                for lx in b.x0..=b.x1 {
                    let (ix, iz) = b.lattice(lx, lz);
                    all.push((i as u32, ix, iz, routes.place_at(&t, b, lx, lz)));
                }
            }
        }
        let steepest = SLOPE_LIMIT_DEG.to_radians().tan() * (1.0 + SLOPE_SLACK);
        let search = |pos: Vec3f, within: f32| {
            let within = within.min(NEAR_MOST);
            let mut best: Option<((f32, i32, i32, u32), Vec3f)> = None;
            for &(block, ix, iz, at) in &all {
                let off = ((at.x - pos.x).powi(2) + (at.z - pos.z).powi(2)).sqrt();
                let up = (pos.y - at.y).abs();
                if !(off <= within) || up > LOCATE_WITHIN + off * steepest {
                    continue;
                }
                let this = (off * off + up * up, iz, ix, block);
                if best.is_none_or(|(nearest, _)| this < nearest) {
                    best = Some((this, at));
                }
            }
            best.map(|((_, _, _, block), at)| (block, at.x, at.y, at.z))
        };
        let near = |pos: Vec3f, within: f32| {
            routes
                .near(&t, pos, within)
                .map(|(block, at)| (block, at.x, at.y, at.z))
        };

        // Half way between the two columns, in a row below the wall's end.
        let row = 40;
        let z = point(0, row).1;
        let nearer_column = routes
            .at_floor(column, row, Floor::Ground)
            .expect("the lower column's place");
        let further_column = routes
            .at_floor(column + 1, row, Floor::Ground)
            .expect("the next column's place");
        assert!(
            further_column < nearer_column,
            "the next column's block comes first in the map: {further_column}, {nearer_column}"
        );
        let between = spot((west + east) * 0.5, 0.0, z);
        assert_eq!(
            near(between, 1.0),
            Some((nearer_column, west, 0.0, z)),
            "of two places equally near, the lower column's"
        );
        assert_eq!(near(between, 1.0), search(between, 1.0));

        // Bodies all over it, on the ground, a hand over it, in the air
        // under the deck and on the deck, at every reach.
        let (mut asked, mut answered) = (0, 0);
        for kx in 0..18 {
            for kz in 0..14 {
                for y in [0.0, 0.2, 1.3, 2.4] {
                    let body = spot(-9.3 + 1.07 * kx as f32, y, -3.1 + 0.93 * kz as f32);
                    for within in [0.0, 0.3, 1.1, NEAR_MOST, 9.0] {
                        asked += 1;
                        let found = near(body, within);
                        answered += usize::from(found.is_some());
                        assert_eq!(found, search(body, within), "{body:?} within {within}");
                    }
                }
            }
        }
        assert!(
            answered > asked / 3 && answered < asked,
            "{answered} of {asked} answered"
        );
        // And from the lattice's own points: on the ground, under the deck,
        // on it, in the stair, and on the corner where the four tiles meet.
        for (ix, iz, y) in [
            (12, 7, 0.0),
            (3, 2, 0.0),
            (3, 2, 2.4),
            (-30, 0, 1.2),
            (0, 0, 0.0),
            (0, 0, 2.4),
            (-1, -1, 2.4),
        ] {
            let (x, z) = point(ix, iz);
            let body = spot(x, y, z);
            for within in [0.0, 0.2, 2.0] {
                assert_eq!(
                    near(body, within),
                    search(body, within),
                    "{body:?} within {within}"
                );
            }
        }
        let (x, z) = point(12, 7);
        assert_eq!(
            near(spot(x, 0.0, z), 0.0).map(|(_, x, y, z)| (x, y, z)),
            Some((x, 0.0, z)),
            "a reach of nothing finds the place stood on"
        );
    }
}
