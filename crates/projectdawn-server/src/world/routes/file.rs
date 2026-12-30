//! The route map as a file: `data/routes.bin`, written by the `make_routes`
//! tool and compiled into the server, as the ground and what stands on it
//! are.
//!
//! The file says what it was made from (`MadeFrom`): the ground, what stands
//! on it, its waters, and the rules of the making. A world is handed the map
//! only when all four are its own (`for_ground`). With a file that is no map,
//! or a map of other ground, the server runs without one and says so on its
//! boot line (`routes=none (...)`): a stale map is never used, and a missing
//! one never keeps a server from starting. The tests are stricter than the
//! server: a build whose file is not a map of its own ground fails them
//! (`the_compiled_map_is_a_map_of_the_compiled_ground`), so a change to the
//! scenery that forgets the tool does not ship.
//!
//! The format, little-endian:
//!
//! ```text
//! "PDROUTES"                          8 bytes
//! version                             u32
//! made from: ground, obstacles,
//!   waters, rules                     4 x 32 bytes
//! tiles, blocks, ways out             3 x u32 (the ways counted each way)
//! each tile: x, z                     2 x i16
//!            how many blocks          varint
//!   each block: head                  u8: 1 on the ground, 2 a door, 4 two
//!               x0, z0, wide - 1,
//!                 deep - 1            4 varints
//!               floor                 zigzag varint, unless on the ground
//!               doors                 a varint each
//! each block, in order: ways kept     varint
//!   each way: head                    u8: the way (0 to 7), 8 the same steps
//!                                     lead back and are kept here only
//!             the block it leads to   zigzag varint, from this block's number
//!             straight: how far along the border it begins, how many steps
//!             corner: the place it is taken from, from the block's first
//!                                     2 varints
//! SHA-256 of all of it so far         32 bytes
//! ```
//!
//! A way with the same steps leading back is kept once, at the lower-numbered
//! of its two blocks; that is most of them, and halves the file.

use super::make::DOORWAY_REACH;
use super::{
    tile_in_range, Block, Routes, Way, ARRIVES_WITHIN, AT_THE_POINT, BACK, BAND_EDGE, CELL,
    FLOOR_APART, NO_DOOR, PHASE, TILE, WAYS,
};
use crate::world::entity::STEP_ENDS_WITHIN;
use crate::world::fall::FLOOR_MAX_ANGLE_DEG;
use crate::world::obstacles::{
    Obstacles, BODY_HEIGHT, BODY_RADIUS, DEFLECT_EPS, FREE_SLACK, OVER_SLACK, PASSES,
    PIECE_STRETCH, PLACE_STEPS, STEP_UP, SUBSTEP,
};
use crate::world::roam::SETTLEMENTS;
use crate::world::terrain::{Terrain, DECK_EPS, PAST_A_TOP, SLOPE_LIMIT_DEG, SLOPE_SLACK};
use crate::world::water::{Waters, FLOAT_DRAFT, RIVER_REACH, WATER_REACH};
use sha2::{Digest, Sha256};
use std::sync::{Arc, OnceLock};

/// The map this binary was built with. An empty file is no map, and a server
/// built with one runs without routes.
const ROUTES_BIN: &[u8] = include_bytes!("../../../data/routes.bin");

const MAGIC: &[u8; 8] = b"PDROUTES";
pub const VERSION: u32 = 1;
/// The rules of the making. Raise it with any change to the making that gives
/// another map of the same ground (how the flood steps, where it is bounded,
/// how blocks are cut, how a creature's own step is taken), so every file
/// made before the change is refused. The numbers the making reads are in the
/// fingerprint by name (`rules_digest`); this is for what is not a number,
/// and for a number that list does not name.
pub const MAKER: u32 = 1;
const DIGEST_BYTES: usize = 32;
const HEADER_BYTES: usize = 8 + 4 + 4 * DIGEST_BYTES + 3 * 4;
/// The fewest bytes a block takes in the file, and a way kept.
const BLOCK_BYTES_LEAST: usize = 5;
const WAY_BYTES_LEAST: usize = 4;

const HEAD_GROUND: u8 = 1;
const HEAD_DOOR: u8 = 2;
const HEAD_TWO_DOORS: u8 = 4;
const HEAD_BOTH_WAYS: u8 = 8;

/// How to make the file again, for whoever reads a refusal.
pub const MAKE_AGAIN: &str =
    "cargo run --release -p projectdawn-server --bin make_routes -- --out crates/projectdawn-server/data/routes.bin";

/// What a map was made from: a fingerprint each of the ground, of what
/// stands on it, of its waters, and of the rules of the making.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MadeFrom {
    /// The ground's own hash (`Terrain::hash_hex`, whose first twelve digits
    /// the boot line shows).
    pub ground: [u8; DIGEST_BYTES],
    pub obstacles: [u8; DIGEST_BYTES],
    pub waters: [u8; DIGEST_BYTES],
    pub rules: [u8; DIGEST_BYTES],
}

impl MadeFrom {
    /// What a map of `terrain` is made from.
    pub fn of(terrain: &Terrain) -> Self {
        Self {
            ground: ground_digest(terrain),
            obstacles: obstacles_digest(terrain.obstacles()),
            waters: waters_digest(terrain.waters()),
            rules: rules_digest(),
        }
    }

    /// Whether a map made from this is a map of `terrain`; when it is not,
    /// the first thing of the four that is another's. The ground is asked
    /// first: a world on a ground of its own (every test's) is turned away
    /// there.
    pub fn fits(&self, terrain: &Terrain) -> Result<(), String> {
        if self.ground != ground_digest(terrain) {
            return Err(made_from_other("ground"));
        }
        if self.obstacles != obstacles_digest(terrain.obstacles()) {
            return Err(made_from_other("obstacles"));
        }
        if self.waters != waters_digest(terrain.waters()) {
            return Err(made_from_other("waters"));
        }
        if self.rules != rules_digest() {
            return Err(made_from_other("rules of the making"));
        }
        Ok(())
    }

    fn digests(&self) -> [&[u8; DIGEST_BYTES]; 4] {
        [&self.ground, &self.obstacles, &self.waters, &self.rules]
    }
}

/// Why a map made from other `what` than a world's own is not handed to it.
fn made_from_other(what: &str) -> String {
    format!("it was made from other {what} than this server's; make it again: {MAKE_AGAIN}")
}

fn ground_digest(terrain: &Terrain) -> [u8; DIGEST_BYTES] {
    let mut out = [0u8; DIGEST_BYTES];
    if let Ok(bytes) = hex::decode(terrain.hash_hex()) {
        if bytes.len() == DIGEST_BYTES {
            out.copy_from_slice(&bytes);
        }
    }
    out
}

/// Every solid as it was added, in order. Which doors stand open is no part
/// of it: the map is made with all of them open, whatever they stand as.
fn obstacles_digest(obstacles: &Obstacles) -> [u8; DIGEST_BYTES] {
    let mut bytes = Vec::with_capacity(4 + obstacles.len() * 64);
    bytes.extend_from_slice(&(obstacles.len() as u32).to_le_bytes());
    for i in 0..obstacles.len() {
        let Some(p) = obstacles.prism(i) else {
            continue;
        };
        bytes.push(p.flags);
        for v in [p.base, p.top, p.sight_scale] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes.extend_from_slice(&(p.corners.len() as u32).to_le_bytes());
        for c in &p.corners {
            bytes.extend_from_slice(&c.x.to_le_bytes());
            bytes.extend_from_slice(&c.z.to_le_bytes());
        }
    }
    Sha256::digest(&bytes).into()
}

/// The numbers of every water (its name is no part of where it lies).
fn waters_digest(waters: &Waters) -> [u8; DIGEST_BYTES] {
    let mut bytes = Vec::new();
    let count = |bytes: &mut Vec<u8>, n: usize| {
        bytes.extend_from_slice(&(n as u32).to_le_bytes());
    };
    let number = |bytes: &mut Vec<u8>, v: f32| bytes.extend_from_slice(&v.to_le_bytes());
    count(&mut bytes, waters.list().len());
    for w in waters.list() {
        for v in [w.center[0], w.center[1], w.level, w.radius] {
            number(&mut bytes, v);
        }
    }
    count(&mut bytes, waters.seas().len());
    for s in waters.seas() {
        number(&mut bytes, s.level);
        for outline in [&s.outline, &s.open_sea] {
            count(&mut bytes, outline.len());
            for p in outline {
                number(&mut bytes, p[0]);
                number(&mut bytes, p[1]);
            }
        }
    }
    count(&mut bytes, waters.rivers().len());
    for r in waters.rivers() {
        number(&mut bytes, r.width);
        count(&mut bytes, r.points.len());
        for p in &r.points {
            for v in [p.at[0], p.at[1], p.level, p.speed] {
                number(&mut bytes, v);
            }
        }
    }
    Sha256::digest(&bytes).into()
}

/// The numbers the making reads, each by name: the lattice and its eight
/// ways, how a floor of a lattice point is told, a body's size and step, how
/// a step is taken past what stands in the way, the slope a foot takes and
/// the slope an animal is put on, where water lies and the depth that is
/// swum, how far a doorway reaches, and where the ground an animal may be put
/// on is read from (the settlements). And `MAKER`, for what is no number.
///
/// A number the making comes to read that is not named here leaves an old
/// file accepted when it changes: name it here, or raise `MAKER` with the
/// change. (Twelve were not named when this was first written; the review of
/// 2026-12-29. And `PLACE_STEPS`, how many tops a body put down climbs to
/// where it rests and a making begins, was not named when the making came to
/// read it; the fifth read of the same day. And `STEP_ENDS_WITHIN`, how near
/// its point a step of the feet ends to have come to it, was a bare number
/// in `feet_step`; the check of the records against the code, that evening.)
///
/// The feet's other numbers do not reach a step of the flood: it is taken
/// from a standing start straight at a point one lattice step off, and
/// counts only when nothing turned it, held it or slid it (`STRAIGHT_UP`,
/// `DETOUR_BELOW` and the look ahead bear only on a step that goes nowhere
/// or was turned, held or slid). A change to the feet that this list does
/// not see is still met in every `cargo test`: three tiles of the zone's map
/// are walked and two made again (`proofs.rs`).
fn rules_digest() -> [u8; DIGEST_BYTES] {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"PD route map rules");
    bytes.extend_from_slice(&MAKER.to_le_bytes());
    bytes.extend_from_slice(&TILE.to_le_bytes());
    for (dx, dz) in WAYS {
        bytes.extend_from_slice(&dx.to_le_bytes());
        bytes.extend_from_slice(&dz.to_le_bytes());
    }
    for back in BACK {
        bytes.push(back as u8);
    }
    bytes.extend_from_slice(&(PASSES as u32).to_le_bytes());
    bytes.extend_from_slice(&(PLACE_STEPS as u32).to_le_bytes());
    for v in [
        // The lattice, and which floor of a point a step came to.
        CELL,
        PHASE.0,
        PHASE.1,
        FLOOR_APART,
        ARRIVES_WITHIN,
        AT_THE_POINT,
        BAND_EDGE,
        DOORWAY_REACH,
        // A body, and its step past what stands on the ground.
        BODY_RADIUS,
        BODY_HEIGHT,
        STEP_UP,
        STEP_ENDS_WITHIN,
        SUBSTEP,
        PIECE_STRETCH,
        FREE_SLACK,
        OVER_SLACK,
        DEFLECT_EPS,
        DECK_EPS,
        PAST_A_TOP,
        // The ground: what a foot takes, and where an animal is put.
        SLOPE_LIMIT_DEG,
        SLOPE_SLACK,
        FLOOR_MAX_ANGLE_DEG,
        // Water: how deep is swum, and how far a lake and a river reach.
        FLOAT_DRAFT,
        WATER_REACH,
        RIVER_REACH,
    ] {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes.extend_from_slice(&(SETTLEMENTS.len() as u32).to_le_bytes());
    for (x, z) in SETTLEMENTS {
        bytes.extend_from_slice(&x.to_le_bytes());
        bytes.extend_from_slice(&z.to_le_bytes());
    }
    Sha256::digest(&bytes).into()
}

fn put(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// The way back of `way` out of block `i`: the same steps taken the other
/// way, from the block it leads into.
fn way_back(i: u32, block: &Block, way: &Way) -> Way {
    let (_, from) = Routes::beyond(block, way.way, way.from.0, way.from.1);
    Way {
        to: i,
        way: BACK[usize::from(way.way & 7)] as u8,
        from,
        len: way.len,
    }
}

/// The file's bytes for `routes`, made from `made_from`.
pub fn encode(routes: &Routes, made_from: &MadeFrom) -> Vec<u8> {
    let blocks = routes.blocks();
    let mut out = Vec::with_capacity(HEADER_BYTES + blocks.len() * 8 + routes.way_count() * 3);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    for digest in made_from.digests() {
        out.extend_from_slice(digest);
    }
    out.extend_from_slice(&(routes.tile_count() as u32).to_le_bytes());
    out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
    out.extend_from_slice(&(routes.way_count() as u32).to_le_bytes());

    let mut i = 0;
    while i < blocks.len() {
        let tile = blocks[i].tile;
        let end = i + blocks[i..].iter().take_while(|b| b.tile == tile).count();
        out.extend_from_slice(&tile.0.to_le_bytes());
        out.extend_from_slice(&tile.1.to_le_bytes());
        put(&mut out, (end - i) as u64);
        for b in &blocks[i..end] {
            let doors = b.doors.iter().filter(|d| **d != NO_DOOR).count();
            let head = if b.ground { HEAD_GROUND } else { 0 }
                | match doors {
                    0 => 0,
                    1 => HEAD_DOOR,
                    _ => HEAD_DOOR | HEAD_TWO_DOORS,
                };
            out.push(head);
            for v in [
                b.x0,
                b.z0,
                b.x1.saturating_sub(b.x0),
                b.z1.saturating_sub(b.z0),
            ] {
                put(&mut out, u64::from(v));
            }
            if !b.ground {
                put(&mut out, zigzag(i64::from(b.band)));
            }
            for door in b.doors.iter().take(doors) {
                put(&mut out, u64::from(*door));
            }
        }
        i = end;
    }

    for (i, b) in blocks.iter().enumerate() {
        // A way whose steps lead back the same is kept at the lower-numbered
        // of its two blocks only.
        let kept: Vec<(&Way, bool)> = routes
            .ways_out(i as u32)
            .iter()
            .filter_map(|way| {
                let back = way_back(i as u32, b, way);
                let both = routes.ways_out(way.to).binary_search(&back).is_ok();
                (!both || way.to as usize > i).then_some((way, both))
            })
            .collect();
        put(&mut out, kept.len() as u64);
        for (way, both) in kept {
            out.push(way.way | if both { HEAD_BOTH_WAYS } else { 0 });
            put(&mut out, zigzag(i64::from(way.to) - i as i64));
            match way.way {
                0 | 1 => {
                    put(&mut out, u64::from(way.from.1.saturating_sub(b.z0)));
                    put(&mut out, u64::from(way.len));
                }
                2 | 3 => {
                    put(&mut out, u64::from(way.from.0.saturating_sub(b.x0)));
                    put(&mut out, u64::from(way.len));
                }
                _ => {
                    put(&mut out, u64::from(way.from.0.saturating_sub(b.x0)));
                    put(&mut out, u64::from(way.from.1.saturating_sub(b.z0)));
                }
            }
        }
    }
    let digest = Sha256::digest(&out);
    out.extend_from_slice(&digest);
    out
}

fn cut_short() -> String {
    "the file is cut short".to_string()
}

/// The file's bytes, read in order; nothing it is asked for is taken on
/// trust.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(cut_short)?;
        let piece = &self.bytes[self.at..end];
        self.at = end;
        Ok(piece)
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn i16(&mut self) -> Result<i16, String> {
        let b = self.take(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn digest(&mut self) -> Result<[u8; DIGEST_BYTES], String> {
        let mut out = [0u8; DIGEST_BYTES];
        out.copy_from_slice(self.take(DIGEST_BYTES)?);
        Ok(out)
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err("a number in the file runs on too long".into())
    }

    /// A number no greater than `most`.
    fn upto(&mut self, most: u64, what: &str) -> Result<u64, String> {
        let v = self.varint()?;
        if v > most {
            return Err(format!("{what} {v} is out of range"));
        }
        Ok(v)
    }
}

/// A map read from its file: the map, what it was made from, and the first
/// twelve hex digits of the file's SHA-256 (the boot line's `hash`).
#[derive(Debug, Clone)]
pub struct Parsed {
    pub routes: Routes,
    pub made_from: MadeFrom,
    pub hash_hex: String,
}

/// The map a file holds. Refused with a reason: a short file, the wrong magic
/// or version, a hash that does not match (a hand edit, a file cut short), a
/// count the bytes do not bear out, a block or a way out that is none
/// (`Routes::check`). Whatever the bytes are, this neither panics nor takes
/// more memory than a small multiple of the file's own size (some twenty
/// times, for a file made to be the worst).
pub fn parse(bytes: &[u8]) -> Result<Parsed, String> {
    if bytes.len() < HEADER_BYTES + DIGEST_BYTES {
        return Err(format!("{} bytes is not a whole file", bytes.len()));
    }
    let body_end = bytes.len() - DIGEST_BYTES;
    let mut r = Reader {
        bytes: &bytes[..body_end],
        at: 0,
    };
    if r.take(MAGIC.len())? != MAGIC.as_slice() || r.u32()? != VERSION {
        return Err("wrong magic or version".into());
    }
    let digest = Sha256::digest(&bytes[..body_end]);
    if digest.as_slice() != &bytes[body_end..] {
        return Err("the file does not match its own hash (edited by hand, or cut short)".into());
    }
    let made_from = MadeFrom {
        ground: r.digest()?,
        obstacles: r.digest()?,
        waters: r.digest()?,
        rules: r.digest()?,
    };
    let (tiles, block_count, way_count) = (r.u32()?, r.u32()? as usize, r.u32()? as usize);
    if block_count > body_end / BLOCK_BYTES_LEAST || way_count / 2 > body_end / WAY_BYTES_LEAST {
        return Err("the file declares more than it could hold".into());
    }

    let side = u64::from(TILE as u32) - 1;
    let mut blocks: Vec<Block> = Vec::with_capacity(block_count);
    for _ in 0..tiles {
        let tile = (r.i16()?, r.i16()?);
        // Before any way of it is read: a way's far end is worked out from
        // its block's tile (`way_back`).
        if !tile_in_range(tile) {
            return Err(format!("a tile with no number: {tile:?}"));
        }
        let n = r.upto((block_count - blocks.len()) as u64, "a tile's block count")?;
        for _ in 0..n {
            let head = r.byte()?;
            if head & !(HEAD_GROUND | HEAD_DOOR | HEAD_TWO_DOORS) != 0
                || (head & HEAD_TWO_DOORS != 0 && head & HEAD_DOOR == 0)
            {
                return Err(format!("block {} has the head {head}", blocks.len()));
            }
            let x0 = r.upto(side, "a block's x")? as u16;
            let z0 = r.upto(side, "a block's z")? as u16;
            let x1 = x0 + r.upto(side - u64::from(x0), "a block's width")? as u16;
            let z1 = z0 + r.upto(side - u64::from(z0), "a block's depth")? as u16;
            let ground = head & HEAD_GROUND != 0;
            let band = if ground {
                0
            } else {
                i16::try_from(unzigzag(r.varint()?))
                    .map_err(|_| format!("block {} is on no floor", blocks.len()))?
            };
            let mut doors = [NO_DOOR; 2];
            let named = match head & (HEAD_DOOR | HEAD_TWO_DOORS) {
                0 => 0,
                HEAD_DOOR => 1,
                _ => 2,
            };
            for door in doors.iter_mut().take(named) {
                *door = r.upto(u64::from(NO_DOOR) - 1, "a door")? as u16;
            }
            blocks.push(Block {
                tile,
                x0,
                z0,
                x1,
                z1,
                ground,
                band,
                doors,
            });
        }
    }
    if blocks.len() != block_count {
        return Err(format!(
            "the file declares {block_count} blocks and holds {}",
            blocks.len()
        ));
    }

    let mut ways: Vec<Vec<Way>> = vec![Vec::new(); blocks.len()];
    let mut read = 0usize;
    for i in 0..blocks.len() {
        let b = blocks[i];
        let kept = r.upto((body_end / WAY_BYTES_LEAST) as u64, "a block's way count")?;
        for _ in 0..kept {
            let head = r.byte()?;
            if head & !(7 | HEAD_BOTH_WAYS) != 0 {
                return Err(format!("block {i} has a way with the head {head}"));
            }
            // (Added unchecked, a number made to be the largest there is
            // overflowed here, which is a panic in a test build; the review
            // of 2026-12-29.)
            let to = unzigzag(r.varint()?)
                .checked_add(i as i64)
                .filter(|to| (0..blocks.len() as i64).contains(to) && *to != i as i64)
                .ok_or_else(|| format!("block {i} has a way out to no block"))?;
            let (wide, deep) = (u64::from(b.x1 - b.x0), u64::from(b.z1 - b.z0));
            let way = match head & 7 {
                w @ (0 | 1) => {
                    let along = r.upto(deep, "where a way begins")? as u16;
                    let len = r.upto(deep - u64::from(along) + 1, "a way's length")? as u16;
                    Way {
                        to: to as u32,
                        way: w,
                        from: (if w == 0 { b.x1 } else { b.x0 }, b.z0 + along),
                        len,
                    }
                }
                w @ (2 | 3) => {
                    let along = r.upto(wide, "where a way begins")? as u16;
                    let len = r.upto(wide - u64::from(along) + 1, "a way's length")? as u16;
                    Way {
                        to: to as u32,
                        way: w,
                        from: (b.x0 + along, if w == 2 { b.z1 } else { b.z0 }),
                        len,
                    }
                }
                w => Way {
                    to: to as u32,
                    way: w,
                    from: (
                        b.x0 + r.upto(wide, "a corner way's place")? as u16,
                        b.z0 + r.upto(deep, "a corner way's place")? as u16,
                    ),
                    len: 1,
                },
            };
            ways[i].push(way);
            read += 1;
            if head & HEAD_BOTH_WAYS != 0 {
                ways[to as usize].push(way_back(i as u32, &b, &way));
                read += 1;
            }
            if read > way_count {
                return Err("the file holds more ways out than it declares".into());
            }
        }
    }
    if read != way_count {
        return Err(format!(
            "the file declares {way_count} ways out and holds {read}"
        ));
    }
    if r.at != body_end {
        return Err("the file runs on after its map".into());
    }
    let routes = Routes::from_parts(blocks, ways);
    if routes.way_count() != way_count || routes.tile_count() != tiles as usize {
        return Err("the file names a way out twice, or a tile twice".into());
    }
    routes.check()?;
    Ok(Parsed {
        routes,
        made_from,
        hash_hex: digest.iter().take(6).map(|b| format!("{b:02x}")).collect(),
    })
}

/// The compiled file, read once: its map to share, or why it is none.
struct Compiled {
    routes: Arc<Routes>,
    made_from: MadeFrom,
    hash_hex: String,
}

fn compiled() -> &'static Result<Compiled, String> {
    static COMPILED: OnceLock<Result<Compiled, String>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        parse(ROUTES_BIN).map(|p| Compiled {
            routes: Arc::new(p.routes),
            made_from: p.made_from,
            hash_hex: p.hash_hex,
        })
    })
}

/// The ground a file says it is a map of, from its first lines alone; `None`
/// for bytes that do not begin as a file of this version does.
fn ground_named(bytes: &[u8]) -> Option<[u8; DIGEST_BYTES]> {
    let head = bytes.get(..MAGIC.len() + 4 + DIGEST_BYTES)?;
    let (magic, rest) = head.split_at(MAGIC.len());
    let (version, ground) = rest.split_at(4);
    if magic != MAGIC.as_slice() || version != VERSION.to_le_bytes().as_slice() {
        return None;
    }
    ground.try_into().ok()
}

/// The compiled file, when it is a map of `terrain`; otherwise why not.
fn compiled_for(terrain: &Terrain) -> Result<&'static Compiled, String> {
    // A world on a ground of its own (every test's) is turned away by the
    // file's first lines, before the map in it is read at all: reading it is
    // most of what a map costs to hand over, and that world is owed none.
    if ground_named(ROUTES_BIN).is_some_and(|ground| ground != ground_digest(terrain)) {
        return Err(made_from_other("ground"));
    }
    let file = compiled().as_ref().map_err(Clone::clone)?;
    file.made_from.fits(terrain)?;
    Ok(file)
}

/// The compiled map, when it is a map of `terrain` (the ground, what stands
/// on it and its waters); otherwise why not. The one place a world gets a
/// route map from.
pub fn for_ground(terrain: &Terrain) -> Result<Arc<Routes>, String> {
    compiled_for(terrain).map(|file| Arc::clone(&file.routes))
}

/// `ground` with the compiled map handed to it, when that is a map of it,
/// and what the world's start says of it: the map's size, or why there is
/// none. How a world comes by its route map.
pub fn handed(ground: Terrain) -> (Terrain, Result<String, String>) {
    match for_ground(&ground) {
        Ok(routes) => {
            let line = routes.describe();
            (ground.with_routes(routes), Ok(line))
        }
        Err(why) => (ground, Err(why)),
    }
}

/// The boot line's `routes=`: the compiled map's size and its file's hash
/// when it is a map of `terrain`, or `none` and why.
pub fn describe_for(terrain: &Terrain) -> String {
    match compiled_for(terrain) {
        Ok(file) => format!("{}, hash {}", file.routes.describe(), file.hash_hex),
        Err(why) => format!("none ({why})"),
    }
}

/// The same for the ground this binary compiles in, with what stands on it.
pub fn describe_compiled() -> String {
    let ground = crate::world::terrain::compiled()
        .clone()
        .with_obstacles(Arc::clone(crate::world::obstacles::compiled()));
    describe_for(&ground)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
    use crate::world::routes::make;
    use crate::world::water::Water;

    fn anywhere(_: f32, _: f32) -> bool {
        true
    }

    fn quiet(_: &str) {}

    fn slab(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Prism {
        Prism {
            flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
            ..Prism::rect(x0, z0, x1, z1, base, top)
        }
    }

    /// What stands on the little town: a stair up to a deck that runs over a
    /// tile line, a room with a door, and a wall with a gap in it.
    fn solids() -> Vec<Prism> {
        let mut prisms: Vec<Prism> = (0..6)
            .map(|k| {
                let x = -8.6 + 0.6 * k as f32;
                slab(x, -1.0, x + 0.6, 1.0, 0.0, 0.4 * (k + 1) as f32)
            })
            .collect();
        prisms.push(slab(-5.0, -1.0, 6.0, 1.0, 2.2, 2.4));
        prisms.extend([
            Prism::rect(3.8, 3.8, 4.2, 7.3, 0.0, 3.0),
            Prism::rect(3.8, 8.7, 4.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 11.8, 12.2, 12.2, 0.0, 3.0),
            Prism::rect(3.8, 3.8, 12.2, 4.2, 0.0, 3.0),
            Prism::rect(11.8, 3.8, 12.2, 12.2, 0.0, 3.0),
            Prism::door(3.9, 7.3, 4.1, 8.7, 0.0, 2.2),
            Prism::rect(-12.0, -9.2, -3.0, -8.8, 0.0, 3.0),
            Prism::rect(-1.6, -9.2, 9.0, -8.8, 0.0, 3.0),
        ]);
        prisms
    }

    fn ground(prisms: &[Prism]) -> Terrain {
        Terrain::flat(8, 4.0, 0.0).with_obstacles(Arc::new(
            Obstacles::from_prisms(prisms).expect("good prisms"),
        ))
    }

    /// The little town and its map: blocks on the ground, on tops and in a
    /// doorway, ways that lead both ways and ways that lead one.
    fn town() -> (Terrain, Routes) {
        let t = ground(&solids());
        let (routes, stats) = make::make(&t, &anywhere, None, 2, &quiet);
        assert!(stats.one_way > 0 && stats.door_blocks > 0);
        assert!(routes.blocks().iter().any(|b| !b.ground));
        assert!(routes.blocks().iter().any(|b| b.ground));
        (t, routes)
    }

    /// The file's bytes with the hash at its end made right again, so a
    /// change to them is read and not just caught by the hash.
    fn sealed(mut body: Vec<u8>) -> Vec<u8> {
        let digest = Sha256::digest(&body);
        body.extend_from_slice(&digest);
        body
    }

    #[test]
    fn a_map_reads_back_from_its_file_as_it_was_written() {
        let (t, routes) = town();
        let from = MadeFrom::of(&t);
        let bytes = encode(&routes, &from);
        let read = parse(&bytes).expect("a whole file");
        assert_eq!(read.routes, routes);
        assert_eq!(read.made_from, from);
        assert_eq!(read.hash_hex.len(), 12);
        assert_eq!(read.routes.check(), Ok(()));
        // Written twice it is the same bytes: a map of one ground is one file.
        assert_eq!(encode(&read.routes, &read.made_from), bytes);
        // A way that leads back the same is kept once: the file holds fewer
        // ways than the map has.
        let mut both = 0;
        for i in 0..routes.block_count() as u32 {
            let b = routes.block(i).expect("a block");
            for way in routes.ways_out(i) {
                let back = way_back(i, b, way);
                if routes.ways_out(way.to).binary_search(&back).is_ok() {
                    both += 1;
                }
            }
        }
        assert!(both > 0 && both < routes.way_count(), "{both}");
        // No map at all is a file too.
        let none = Routes::default();
        let read = parse(&encode(&none, &from)).expect("an empty map");
        assert_eq!((read.routes.block_count(), read.routes.way_count()), (0, 0));
    }

    #[test]
    fn a_file_that_is_no_map_is_refused_and_nothing_it_holds_is_taken_on_trust() {
        let (t, routes) = town();
        let bytes = encode(&routes, &MadeFrom::of(&t));
        assert!(parse(&[]).is_err());
        // Cut short anywhere.
        for len in 0..bytes.len() {
            assert!(parse(&bytes[..len]).is_err(), "cut to {len} bytes");
        }
        // Any one byte changed: the file no longer matches its own hash.
        for at in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[at] ^= 0x41;
            assert!(parse(&changed).is_err(), "byte {at} changed");
        }
        // The same with the hash made right again, so the changed bytes are
        // read: whatever they say is refused, or is a map that holds together
        // (`Routes::check`). Nothing panics and nothing is read past the end.
        let body = &bytes[..bytes.len() - DIGEST_BYTES];
        let (mut refused, mut read) = (0, 0);
        for at in 0..body.len() {
            for flip in [0x01u8, 0x7f, 0x80, 0xff] {
                let mut changed = body.to_vec();
                changed[at] ^= flip;
                match parse(&sealed(changed)) {
                    Ok(p) => {
                        assert_eq!(p.routes.check(), Ok(()));
                        read += 1;
                    }
                    Err(_) => refused += 1,
                }
            }
        }
        // What it was made from is no part of the map: a change there reads.
        assert!(
            read >= 4 * 4 * DIGEST_BYTES && refused > read,
            "{read} read, {refused} refused"
        );
        // The wrong magic, another version, a count the bytes do not bear
        // out, and bytes after the map.
        let with = |at: usize, value: &[u8]| {
            let mut changed = body.to_vec();
            changed[at..at + value.len()].copy_from_slice(value);
            parse(&sealed(changed))
        };
        assert!(with(0, b"PDROUTEX").is_err());
        assert!(with(8, &(VERSION + 1).to_le_bytes()).is_err());
        let counts = 8 + 4 + 4 * DIGEST_BYTES;
        let held = [
            routes.tile_count() as u32,
            routes.block_count() as u32,
            routes.way_count() as u32,
        ];
        assert!(held.iter().all(|n| *n > 1));
        for (which, held) in held.iter().enumerate() {
            for value in [0u32, 1, held - 1, held + 1, u32::MAX, 1 << 30] {
                assert!(
                    with(counts + 4 * which, &value.to_le_bytes()).is_err(),
                    "count {which} of {held} given as {value}"
                );
            }
        }
        let mut longer = body.to_vec();
        longer.push(0);
        assert!(parse(&sealed(longer)).is_err());
    }

    /// A file's first lines: its magic, its version, nothing it was made
    /// from, and how many tiles, blocks and ways out it says it holds.
    fn header(tiles: u32, blocks: u32, ways: u32) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 4 * DIGEST_BYTES]);
        for count in [tiles, blocks, ways] {
            bytes.extend_from_slice(&count.to_le_bytes());
        }
        bytes
    }

    /// A file's bytes from its parts, its hash made right: the tiles, each
    /// with blocks of one place on the ground at the `x` given (and z 0),
    /// how many ways out it says it holds, and the bytes of its ways out,
    /// block after block.
    fn crafted(tiles: &[((i16, i16), &[u16])], ways: u32, way_bytes: &[u8]) -> Vec<u8> {
        let blocks: usize = tiles.iter().map(|(_, xs)| xs.len()).sum();
        let mut bytes = header(tiles.len() as u32, blocks as u32, ways);
        for (tile, xs) in tiles {
            bytes.extend_from_slice(&tile.0.to_le_bytes());
            bytes.extend_from_slice(&tile.1.to_le_bytes());
            put(&mut bytes, xs.len() as u64);
            for x in *xs {
                bytes.push(HEAD_GROUND);
                put(&mut bytes, u64::from(*x));
                bytes.extend_from_slice(&[0, 0, 0]);
            }
        }
        bytes.extend_from_slice(way_bytes);
        sealed(bytes)
    }

    /// A file written by hand to be read wrong: its hash is right (a hash is
    /// no secret), and what it says is refused all the same, with a reason
    /// and never a panic. A way out to a block as far off as a number goes
    /// overflowed the sum that finds it; a tile at the end of the range let
    /// a way come round to the far end of it.
    #[test]
    fn a_file_made_to_be_read_wrong_is_refused() {
        let east = zigzag(1) as u8;
        let side_by_side: &[((i16, i16), &[u16])] = &[((0, 0), &[0, 1])];
        // Sound, to begin with: the first block's way east into the second,
        // kept as one way, and as a way that leads back as well.
        let read = parse(&crafted(side_by_side, 1, &[1, 0, east, 0, 1, 0])).expect("a map");
        assert_eq!((read.routes.block_count(), read.routes.way_count()), (2, 1));
        let both = [1, HEAD_BOTH_WAYS, east, 0, 1, 0];
        let read = parse(&crafted(side_by_side, 2, &both)).expect("a map");
        assert_eq!((read.routes.block_count(), read.routes.way_count()), (2, 2));
        // The second block's way to a block as far off as a number goes,
        // each way, kept as one way and as one that leads back.
        for far in [u64::MAX - 1, u64::MAX, u64::MAX - 3, 1 << 62, 1 << 40, 6] {
            for head in [1, 1 | HEAD_BOTH_WAYS] {
                let mut ways = vec![0, 1, head];
                put(&mut ways, far);
                ways.extend_from_slice(&[0, 1]);
                let why = parse(&crafted(side_by_side, 1, &ways)).expect_err("to no block");
                assert!(why.contains("to no block"), "{far} {head}: {why}");
            }
        }
        // A tile at the end of the range, and a way out of it that leads
        // back: where the way back begins is worked out from the tile.
        let last = (TILE - 1) as u16;
        for (tile, way) in [((i16::MAX, 0), 0u8), ((0, i16::MIN), 3)] {
            let blocks: &[((i16, i16), &[u16])] = &[(tile, &[last, 0])];
            let ways = [1, way | HEAD_BOTH_WAYS, east, 0, 1, 0];
            let why = parse(&crafted(blocks, 2, &ways)).expect_err("a tile with no number");
            assert!(why.contains("no number"), "{tile:?}: {why}");
        }
        // The same way out twice, with the count to match; and a tile twice.
        let twice = [2, 0, east, 0, 1, 0, east, 0, 1, 0];
        let why = parse(&crafted(side_by_side, 2, &twice)).expect_err("a way out twice");
        assert!(why.contains("twice"), "{why}");
        let split: &[((i16, i16), &[u16])] = &[((0, 0), &[0]), ((0, 0), &[1])];
        let why = parse(&crafted(split, 0, &[0, 0])).expect_err("a tile twice");
        assert!(why.contains("twice"), "{why}");
        assert!(parse(&crafted(side_by_side, 0, &[0, 0])).is_ok());
        // More ways out than it says, and fewer: each told for what it is,
        // and so is a way out twice with the count of the one way it is.
        let one = [1, 0, east, 0, 1, 0];
        for (said, ways, told) in [
            (0, &one[..], "more ways out than it declares"),
            (2, &one[..], "declares 2 ways out and holds 1"),
            (3, &one[..], "declares 3 ways out and holds 1"),
            (1, &twice[..], "more ways out than it declares"),
        ] {
            let why = parse(&crafted(side_by_side, said, ways)).expect_err("a count not borne out");
            assert!(why.contains(told), "{said}: {why}");
        }
        // Counts the bytes could never hold are refused before anything is
        // read, or any room made for them.
        for which in [1, 2] {
            for value in [u32::MAX, 1 << 30] {
                let mut counts = [1u32, 2, 1];
                counts[which] = value;
                let mut bytes = header(counts[0], counts[1], counts[2]);
                bytes.extend_from_slice(&[0; 16]);
                let why = parse(&sealed(bytes)).expect_err("more than it could hold");
                assert!(
                    why.contains("more than it could hold"),
                    "{which} {value}: {why}"
                );
            }
        }
    }

    /// A way whose steps lead back the same is kept once in the file, at the
    /// lower-numbered of its two blocks: two blocks that step to each other
    /// take no more of the file than two of which one steps to the other.
    #[test]
    fn a_way_that_leads_back_is_kept_once() {
        let block = |x: u16| Block {
            tile: (0, 0),
            x0: x,
            z0: 0,
            x1: x,
            z1: 3,
            ground: true,
            band: 0,
            doors: [NO_DOOR; 2],
        };
        let way = |to: u32, way: u8, x: u16| Way {
            to,
            way,
            from: (x, 0),
            len: 4,
        };
        let blocks = vec![block(0), block(1)];
        let forth = vec![way(1, 0, 0)];
        let back = vec![way(0, 1, 1)];
        let from = MadeFrom {
            ground: [1; DIGEST_BYTES],
            obstacles: [2; DIGEST_BYTES],
            waters: [3; DIGEST_BYTES],
            rules: [4; DIGEST_BYTES],
        };
        let both_ways = Routes::from_parts(blocks.clone(), vec![forth.clone(), back.clone()]);
        let one_way = Routes::from_parts(blocks.clone(), vec![forth, Vec::new()]);
        let other_way = Routes::from_parts(blocks, vec![Vec::new(), back]);
        let (both_bytes, one_bytes, other_bytes) = (
            encode(&both_ways, &from),
            encode(&one_way, &from),
            encode(&other_way, &from),
        );
        assert_eq!(both_bytes.len(), one_bytes.len(), "kept once");
        assert_eq!(other_bytes.len(), one_bytes.len());
        // And each reads back as it was, the way back with it.
        for (map, bytes, ways) in [
            (&both_ways, &both_bytes, 2),
            (&one_way, &one_bytes, 1),
            (&other_way, &other_bytes, 1),
        ] {
            let read = parse(bytes).expect("a whole file");
            assert_eq!(&read.routes, map);
            assert_eq!(read.routes.way_count(), ways);
        }
    }

    #[test]
    fn a_map_of_other_ground_is_refused() {
        let (t, _) = town();
        let from = MadeFrom::of(&t);
        assert_eq!(from.fits(&t), Ok(()));
        // The doors open or shut, it is the same ground.
        assert_eq!(from.fits(&make::doors_open(&t)), Ok(()));
        // Another height anywhere.
        let mut heights = vec![0.0f32; 81];
        heights[40] = 0.05;
        let other = Terrain::from_heights(8, 4.0, [0.0; 3], 0.0, heights)
            .expect("a ground")
            .with_obstacles(t.obstacles_handle());
        let why = from.fits(&other).expect_err("another ground");
        assert!(
            why.contains("other ground") && why.contains("make_routes"),
            "{why}"
        );
        // One solid moved a hand, one more, one fewer, a door made a wall.
        let mut moved = solids();
        moved[7] = Prism::rect(3.8, 3.8, 4.2, 7.2, 0.0, 3.0);
        let mut more = solids();
        more.push(Prism::rect(-14.0, 10.0, -13.0, 11.0, 0.0, 1.0));
        let mut fewer = solids();
        fewer.pop();
        let mut walled = solids();
        walled[12] = Prism::rect(3.9, 7.3, 4.1, 8.7, 0.0, 2.2);
        for prisms in [moved, more, fewer, walled] {
            let why = from.fits(&ground(&prisms)).expect_err("other solids");
            assert!(why.contains("other obstacles"), "{why}");
        }
        // A pond where there was none.
        let pond = Waters::new(vec![Water {
            name: "a pond".into(),
            center: [-10.0, 10.0],
            level: 0.0,
            radius: 2.0,
        }])
        .expect("a water");
        let wet = t.clone().with_waters(Arc::new(pond));
        let why = from.fits(&wet).expect_err("other waters");
        assert!(why.contains("other waters"), "{why}");
        // Other rules of the making.
        let old = MadeFrom {
            rules: [7; DIGEST_BYTES],
            ..from
        };
        let why = old.fits(&t).expect_err("other rules");
        assert!(why.contains("rules"), "{why}");
    }

    /// Every number of every water is part of what a map is made from: a
    /// lake, a sea and its open water, a river and each point of it.
    #[test]
    fn every_number_of_a_water_is_part_of_what_a_map_is_made_from() {
        use crate::world::water::{River, RiverPoint, Sea};
        let waters = |change: &dyn Fn(&mut Vec<Water>, &mut Vec<Sea>, &mut Vec<River>)| {
            let mut lakes = vec![Water {
                name: "the mere".into(),
                center: [0.0, 0.0],
                level: 0.0,
                radius: 30.0,
            }];
            let mut seas = vec![Sea {
                name: "the bay".into(),
                level: -1.0,
                outline: vec![[100.0, 100.0], [200.0, 100.0], [200.0, 200.0]],
                open_sea: vec![[150.0, 150.0], [200.0, 150.0], [200.0, 200.0]],
            }];
            let mut rivers = vec![River {
                name: "the run".into(),
                width: 24.0,
                points: vec![
                    RiverPoint {
                        at: [-60.0, 0.0],
                        level: 2.0,
                        speed: 1.0,
                    },
                    RiverPoint {
                        at: [-10.0, 0.0],
                        level: 0.0,
                        speed: 0.5,
                    },
                ],
            }];
            change(&mut lakes, &mut seas, &mut rivers);
            let waters = Waters::new(lakes)
                .and_then(|w| w.with_seas(seas))
                .and_then(|w| w.with_rivers(rivers))
                .expect("good waters");
            waters_digest(&waters)
        };
        let as_it_is = waters(&|_, _, _| {});
        assert_eq!(
            as_it_is,
            waters(&|lakes, _, _| lakes[0].name = "renamed".into())
        );
        let changes: [&dyn Fn(&mut Vec<Water>, &mut Vec<Sea>, &mut Vec<River>); 14] = [
            &|lakes, _, _| lakes[0].center[0] = 1.0,
            &|lakes, _, _| lakes[0].center[1] = 1.0,
            &|lakes, _, _| lakes[0].level = 0.005,
            &|lakes, _, _| lakes[0].radius = 31.0,
            &|lakes, _, _| {
                lakes.push(Water {
                    name: "a tarn".into(),
                    center: [300.0, 0.0],
                    level: 5.0,
                    radius: 9.0,
                })
            },
            &|_, seas, _| seas[0].level = -1.5,
            &|_, seas, _| seas[0].outline[1][0] = 210.0,
            &|_, seas, _| seas[0].open_sea[0][1] = 151.0,
            &|_, seas, _| seas[0].open_sea.clear(),
            &|_, _, rivers| rivers[0].width = 26.0,
            &|_, _, rivers| rivers[0].points[0].at[0] = -61.0,
            &|_, _, rivers| rivers[0].points[0].at[1] = 5.0,
            &|_, _, rivers| rivers[0].points[0].level = 3.0,
            &|_, _, rivers| rivers[0].points[1].speed = 0.6,
        ];
        let mut seen = vec![as_it_is];
        for (k, change) in changes.iter().enumerate() {
            let digest = waters(*change);
            assert!(
                !seen.contains(&digest),
                "change {k} is no part of the fingerprint"
            );
            seen.push(digest);
        }
        // And every number of a solid, and how many there are.
        let solid = |change: &dyn Fn(&mut Prism)| {
            let mut prism = Prism::rect(1.0, 2.0, 3.0, 4.0, 0.0, 5.0);
            change(&mut prism);
            obstacles_digest(&Obstacles::from_prisms(&[prism]).expect("a good prism"))
        };
        let as_it_is = solid(&|_| {});
        let changes: [&dyn Fn(&mut Prism); 6] = [
            &|p| p.base = 0.5,
            &|p| p.top = 5.5,
            &|p| p.sight_scale = 0.5,
            &|p| p.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
            &|p| p.corners[2].x = 3.5,
            &|p| p.corners[2].z = 4.5,
        ];
        let mut seen = vec![as_it_is, obstacles_digest(&Obstacles::empty())];
        for (k, change) in changes.iter().enumerate() {
            let digest = solid(*change);
            assert!(
                !seen.contains(&digest),
                "change {k} is no part of the fingerprint"
            );
            seen.push(digest);
        }
    }

    #[test]
    fn a_ground_drops_its_map_when_what_is_on_it_changes() {
        let (t, routes) = town();
        let mapped = t.clone().with_routes(Arc::new(routes));
        assert!(mapped.routes().is_some() && t.routes().is_none());
        assert!(mapped.clone().routes().is_some());
        let rebuilt = mapped.clone().with_obstacles(t.obstacles_handle());
        assert!(rebuilt.routes().is_none());
        let rewatered = mapped.with_waters(Arc::new(Waters::empty()));
        assert!(rewatered.routes().is_none());
    }

    /// The server's own map. This fails when the ground, the scenery or the
    /// waters were changed and the map was not made again: make it, and
    /// commit the file (`MAKE_AGAIN`).
    #[test]
    fn the_compiled_map_is_a_map_of_the_compiled_ground() {
        let ground = crate::world::terrain::compiled()
            .clone()
            .with_obstacles(Arc::clone(crate::world::obstacles::compiled()));
        let file = compiled().as_ref().unwrap_or_else(|why| {
            panic!("data/routes.bin is no map ({why}); make it: {MAKE_AGAIN}")
        });
        if let Err(why) = file.made_from.fits(&ground) {
            panic!("data/routes.bin: {why}");
        }
        let routes = for_ground(&ground).expect("the world is handed it");
        assert!(routes.block_count() > 100_000, "{}", routes.describe());
        let (world, said) = handed(ground.clone());
        assert_eq!(said, Ok(routes.describe()));
        assert_eq!(
            world.routes().map(Routes::block_count),
            Some(routes.block_count())
        );
        let line = describe_compiled();
        assert!(
            line.contains(" blocks, ") && line.ends_with(&format!("hash {}", file.hash_hex)),
            "{line}"
        );
        // And a world on a ground of its own is handed none.
        let plate = Terrain::flat(8, 4.0, 0.0);
        let why = for_ground(&plate).expect_err("no map of a test's plate");
        assert!(why.contains("other ground"), "{why}");
        assert!(describe_for(&plate).starts_with("none ("));
        let (world, said) = handed(plate);
        assert!(world.routes().is_none() && said.is_err());
        // Nor is the compiled ground with other things standing on it, or
        // with other waters: the ground alone is not what the map is of.
        let bare = crate::world::terrain::compiled().clone();
        let why = for_ground(&bare).expect_err("nothing stands on it");
        assert!(why.contains("other obstacles"), "{why}");
        let (world, said) = handed(bare);
        assert!(world.routes().is_none() && said.is_err());
        let dry = ground.clone().with_waters(Arc::new(Waters::empty()));
        let why = for_ground(&dry).expect_err("no water in it");
        assert!(why.contains("other waters"), "{why}");
        assert!(describe_for(&dry).starts_with("none ("));
        // The file's first lines name the ground it is a map of, which is
        // how such a world is turned away before the map is read.
        assert_eq!(ground_named(ROUTES_BIN), Some(file.made_from.ground));
        assert_eq!(ground_named(&ROUTES_BIN[..40]), None);
        let mut other_version = ROUTES_BIN[..60].to_vec();
        other_version[8] ^= 1;
        assert_eq!(ground_named(&other_version), None);
    }

    /// A world started on the compiled ground stands on ground that has the
    /// map, and keeps it whatever its doors do: the ground the world's start
    /// builds is the one every step after it reads (`tick::world_ground`).
    /// A world on a test's own ground is handed none, and is told why.
    #[test]
    fn a_world_on_the_compiled_ground_starts_with_its_map() {
        let (world, said) = crate::world::tick::world_ground(
            crate::world::terrain::compiled(),
            crate::world::obstacles::compiled(),
        );
        assert_eq!(
            said.as_deref().ok(),
            world.routes().map(Routes::describe).as_deref()
        );
        let blocks = world.routes().map(Routes::block_count);
        assert!(blocks.is_some_and(|n| n > 100_000), "{blocks:?}");
        // Its doors are its own, and shut to begin with; one opened, the
        // ground is the ground the map was made from, and has it still.
        assert!(world.obstacles().door_count() > 0);
        assert!(!world.obstacles().is_open(0));
        assert!(!crate::world::obstacles::compiled().is_open(0));
        world.obstacles().set_open(0, true);
        assert!(world.obstacles().is_open(0));
        assert!(
            !crate::world::obstacles::compiled().is_open(0),
            "a world's doors are its own"
        );
        assert_eq!(world.routes().map(Routes::block_count), blocks);
        assert!(for_ground(&world).is_ok(), "a door open, the same ground");
        // A test's ground.
        let plate = Terrain::flat(8, 4.0, 0.0);
        let (world, said) = crate::world::tick::world_ground(
            &plate,
            &crate::world::obstacles::Obstacles::from_prisms(&[]).expect("no prisms"),
        );
        assert!(world.routes().is_none());
        assert!(said.is_err_and(|why| why.contains("other ground")));
        // The compiled ground with nothing standing on it.
        let (world, said) = crate::world::tick::world_ground(
            crate::world::terrain::compiled(),
            &crate::world::obstacles::Obstacles::from_prisms(&[]).expect("no prisms"),
        );
        assert!(world.routes().is_none());
        assert!(said.is_err_and(|why| why.contains("other obstacles")));
    }

    /// A block or a way out written as none is: a head with a bit that means
    /// nothing, a second door with no first, a floor or a door past the last
    /// there is. Each is refused with its reason, and read as it stands when
    /// it is written right.
    #[test]
    fn a_block_or_a_way_written_as_none_is_is_refused() {
        // One tile, its blocks as written here, and no way out of any.
        let file = |blocks: &[&[u8]], ways: u32, way_bytes: &[u8]| {
            let mut bytes = header(1, blocks.len() as u32, ways);
            bytes.extend_from_slice(&[0, 0, 0, 0]);
            put(&mut bytes, blocks.len() as u64);
            for block in blocks {
                bytes.extend_from_slice(block);
            }
            bytes.extend_from_slice(way_bytes);
            parse(&sealed(bytes))
        };
        // A block's bytes: its head, then x, z, width less one, depth less
        // one, and whatever follows.
        let block = |head: u8, x: u8, rest: &[u8]| {
            let mut bytes = vec![head, x, 0, 0, 0];
            bytes.extend_from_slice(rest);
            bytes
        };
        let floor = |band: i64| {
            let mut bytes = Vec::new();
            put(&mut bytes, zigzag(band));
            bytes
        };
        let door = |id: u64| {
            let mut bytes = Vec::new();
            put(&mut bytes, id);
            bytes
        };
        // Written right: on the ground, on a floor, in a doorway, in two.
        let read = file(
            &[
                &block(HEAD_GROUND, 0, &[]),
                &block(0, 1, &floor(7)),
                &block(HEAD_GROUND | HEAD_DOOR, 2, &door(3)),
                &block(
                    HEAD_GROUND | HEAD_DOOR | HEAD_TWO_DOORS,
                    3,
                    &[door(3), door(65_534)].concat(),
                ),
            ],
            0,
            &[0, 0, 0, 0],
        )
        .expect("a map");
        let blocks = read.routes.blocks();
        assert_eq!((blocks[1].ground, blocks[1].band), (false, 7));
        assert_eq!(blocks[2].doors, [3, NO_DOOR]);
        assert_eq!(blocks[3].doors, [3, 65_534]);
        // Written wrong.
        let lone = |bytes: Vec<u8>| file(&[&bytes], 0, &[0]).expect_err("no block");
        for head in [
            HEAD_GROUND | 0x80,
            HEAD_GROUND | 0x10,
            HEAD_GROUND | HEAD_TWO_DOORS,
        ] {
            let why = lone(block(head, 0, &door(3)));
            assert!(why.contains("has the head"), "{head}: {why}");
        }
        for band in [40_000, -40_000] {
            let why = lone(block(0, 0, &floor(band)));
            assert!(why.contains("is on no floor"), "{band}: {why}");
        }
        let why = lone(block(HEAD_GROUND | HEAD_DOOR, 0, &door(65_535)));
        assert!(why.contains("a door 65535 is out of range"), "{why}");
        // A way out's head: one of the eight ways, and whether it leads back.
        let two: [&[u8]; 2] = [&block(HEAD_GROUND, 0, &[]), &block(HEAD_GROUND, 1, &[])];
        let east = zigzag(1) as u8;
        assert!(file(&two, 1, &[1, 0, east, 0, 1, 0]).is_ok());
        for head in [0x10u8, 0x80, HEAD_BOTH_WAYS | 0x20] {
            let why = file(&two, 1, &[1, head, east, 0, 1, 0]).expect_err("no way");
            assert!(why.contains("has a way with the head"), "{head}: {why}");
        }
        // A number past what its tile or its block can hold, each refused as
        // it is read and for what it is (`Routes::check` would refuse the
        // map it made, later and for another reason): where a block ends,
        let wide = |x: u8, z: u8, width: u64, depth: u64| {
            let mut bytes = vec![HEAD_GROUND, x, z];
            put(&mut bytes, width);
            put(&mut bytes, depth);
            bytes
        };
        let last = (TILE - 1) as u64;
        assert!(file(&[&wide(0, 0, last, last)], 0, &[0]).is_ok());
        for (bytes, told) in [
            (wide(0, 0, last + 1, 0), "a block's width 320 is out"),
            (wide(1, 0, last, 0), "a block's width 319 is out"),
            (wide(0, 0, 0, last + 1), "a block's depth 320 is out"),
            (wide(0, 1, 0, last), "a block's depth 319 is out"),
        ] {
            let why = lone(bytes);
            assert!(why.contains(told), "{told}: {why}");
        }
        // where a way out of a block one place wide and deep begins and
        // ends, along either side, and the place a corner way leaves from,
        for (ways, told) in [
            ([1, 0, east, 0, 2, 0], "a way's length 2 is out"),
            ([1, 0, east, 1, 1, 0], "where a way begins 1 is out"),
            ([1, 2, east, 0, 2, 0], "a way's length 2 is out"),
            ([1, 2, east, 1, 1, 0], "where a way begins 1 is out"),
            ([1, 4, east, 1, 0, 0], "a corner way's place 1 is out"),
            ([1, 4, east, 0, 1, 0], "a corner way's place 1 is out"),
        ] {
            let why = file(&two, 1, &ways).expect_err("no way");
            assert!(why.contains(told), "{ways:?}: {why}");
        }
        // more blocks in a tile than the file says it holds, and more ways
        // out of a block than its bytes could be.
        let mut bytes = header(1, 1, 0);
        bytes.extend_from_slice(&[0, 0, 0, 0, 2]);
        bytes.extend_from_slice(&block(HEAD_GROUND, 0, &[]));
        bytes.extend_from_slice(&block(HEAD_GROUND, 1, &[]));
        bytes.extend_from_slice(&[0, 0]);
        let why = parse(&sealed(bytes)).expect_err("two blocks where one is declared");
        assert!(why.contains("a tile's block count 2 is out"), "{why}");
        let mut many = Vec::new();
        put(&mut many, 1 << 40);
        let why = file(&two, 0, &many).expect_err("more ways than there are bytes");
        assert!(why.contains("a block's way count"), "{why}");
    }
}
