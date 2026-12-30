//! What stands on the ground (`docs/design/obstacle_collision.md`, 2026-11-17):
//! the zone's trees, rocks, walls and set pieces as the server knows them. The
//! client's scenery is baked by its `tools/export_obstacles.gd` into
//! `data/obstacles.bin` and compiled in, so the binary carries the same
//! obstacles the client draws, and the client loads the same bytes
//! (`scripts/zone/zone_obstacles.gd`, the same rule in GDScript).
//!
//! The data is a list of prisms. A prism is one solid of the scenery seen
//! from above: a convex outline in world x and z, counter-clockwise, with the
//! height of its lowest and highest point, and its flags:
//!
//! * `FLAG_WALK`: it stands in a body's way (`Span`,
//!   docs/design/standing_on_scenery.md): from its underside up, at any
//!   height, as a column; a body walks under a solid whose underside is above
//!   its head, and never over one (a body over a rock would have nothing to
//!   land on, since a rock is no floor).
//! * `FLAG_STAND`: its top is a flat floor (a deck, a step, a dais, a flat
//!   rock). A body on foot steps onto it from `STEP_UP` below, and stands on
//!   it (`stand_top`, `Terrain::support`). Only with `FLAG_WALK`.
//! * `FLAG_SIGHT`: it blocks a line of sight where the line passes through the
//!   outline (drawn in by its sight scale, since a cone or a ball is narrower
//!   on average than its widest) between its base and its top.
//! * `FLAG_DOOR`: it is a door's shut leaf (docs/design/interiors_and_doors.md).
//!   While the door stands open the prism is not there at all: nothing walks
//!   into it, stands on it or has its sight stopped by it. The open leaf, drawn
//!   swung back against the wall, is no solid either. Which doors are open is
//!   the one thing here that changes while a world runs (`DoorSwitches`); a
//!   door's id is its place among the door prisms.
//!
//! The walking rule (`resolve`): a step is taken in pieces no longer than
//! `SUBSTEP`; after each, a body whose centre is inside a walk outline grown
//! by the body's radius is moved out the shortest way, which keeps the part of
//! the step along the surface and drops the part into it: a slide. A piece
//! that cannot be settled ends the step where the body last stood free. The
//! server applies it to every step it integrates, so a modified client walks
//! into the server's walls; the client applies the same rule to its own body
//! only so the picture agrees.
//!
//! Every answer is total: a non-finite input moves nothing and sees nothing.

use super::connection::Vec3f;
use super::terrain::DECK_EPS;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;

const OBSTACLES_BIN: &[u8] = include_bytes!("../../data/obstacles.bin");

/// The file: a 12-byte header (magic, version, prism count, little-endian
/// u32), then 32-bit floats (per prism: flags, base, top, sight scale, corner
/// count, then x and z of each corner), then the SHA-256 of everything before
/// it, so a hand edit or a short file is refused.
pub const MAGIC: u32 = 0x424F_4450; // "PDOB"
pub const VERSION: u32 = 3;
const HEADER_BYTES: usize = 12;
const HASH_BYTES: usize = 32;
pub const FLAG_WALK: u8 = 1;
pub const FLAG_SIGHT: u8 = 2;
pub const FLAG_STAND: u8 = 4;
/// A door's shut leaf. Only with all three others: shut, it is a solid like
/// any other.
pub const FLAG_DOOR: u8 = 8;

/// A body's radius for the walking rule: the client's capsule
/// (`scenes/player.tscn`). Mobs and pets use the same one, never a larger, so
/// there is no gap a player fits through and a mob does not.
pub const BODY_RADIUS: f32 = 0.4;
/// A body's height for the walking rule: the client's capsule
/// (`scenes/player.tscn`), for every body, as the radius is.
pub const BODY_HEIGHT: f32 = 2.0;
/// The most a body on foot climbs onto a standable top without a jump:
/// a stair, a step, a low deck. Lockstep with the client's
/// `ZoneObstacles.STEP_UP`.
pub const STEP_UP: f32 = 0.5;
/// The lookup grid's cell, metres.
pub const CELL: f32 = 8.0;
/// A step is taken in pieces no longer than this, so no speed carries a body
/// across a thin outline between two looks.
pub const SUBSTEP: f32 = 0.1;
/// No piece of a step moves a body further than this many times its own
/// length (plus `FREE_SLACK` twice over). A slide never lengthens a step, and
/// rounding a corner lengthens it by a few percent at most; a piece that
/// would move the body further was being squeezed between solids, and ends
/// the step instead. With pieces of `SUBSTEP` this makes crossing a solid
/// impossible whatever the scenery: to stand free on the far side of even a
/// sheet of paper, a body's centre has to travel twice its radius.
pub const PIECE_STRETCH: f32 = 1.5;
/// How many times over the nearby prisms push a piece of a step (a corner
/// between two solids takes more than one).
pub const PASSES: usize = 4;
/// The same, for a body being put somewhere (`clear_of`).
pub const CLEAR_PASSES: usize = 16;
/// `clear_of`'s search when the push-out does not settle: rings this far
/// apart, this many of them, this many points on each.
pub const CLEAR_RING_STEP: f32 = 0.25;
pub const CLEAR_RINGS: usize = 160;
/// The directions tried on each ring, written out (and not computed with a
/// cosine) so every build of the server and the client's copy of the rule try
/// exactly the same points. Sixteen ways round the compass, to two places:
/// they are directions to look in, and need not be exactly a metre long.
pub const CLEAR_SPOKES: [(f32, f32); 16] = [
    (1.0, 0.0),
    (0.92, 0.38),
    (0.7, 0.7),
    (0.38, 0.92),
    (0.0, 1.0),
    (-0.38, 0.92),
    (-0.7, 0.7),
    (-0.92, 0.38),
    (-1.0, 0.0),
    (-0.92, -0.38),
    (-0.7, -0.7),
    (-0.38, -0.92),
    (0.0, -1.0),
    (0.38, -0.92),
    (0.7, -0.7),
    (0.92, -0.38),
];
/// A place a body is put must be one it can walk away from (`can_leave`): a
/// walk of `ESCAPE_REACH` in some direction, sliding as any walk does, has to
/// end at least `ESCAPE_NEED` away. Two rocks and a trunk can close a gap a
/// body fits in and never gets out of; nothing is ever put in one. Closed
/// ground wider than `ESCAPE_NEED` passes this (a body can walk about in it),
/// so the zone must hold none: `obstacles_content.rs` fails on one.
pub const ESCAPE_REACH: f32 = 4.0;
pub const ESCAPE_NEED: f32 = 3.0;
/// Where no straight walk gets away, a winding one is looked for on a grid of
/// this step round the place (`winds_away`): a room is left by its doorway,
/// which no straight walk from most of the room finds.
pub const ESCAPE_CELL: f32 = 0.25;
/// The strides tried where the level leads nowhere (`climbs_away`): long ones, then
/// short ones, which find the way out of a tight corner. A player's are hops too,
/// onto and over the things about it, and for a player the long strides of both
/// kinds come before the short ones of either (`player_stands_on`).
const WALKS: [&[f32]; 2] = [&[ESCAPE_CELL], &[SUBSTEP]];
const HOPS: [&[f32]; 2] = [&[ESCAPE_CELL, 0.5, 1.0], &[SUBSTEP, 0.5, 1.0]];
/// What one placement may spend finding out whether a body can leave a spot
/// (`Effort`): for the spot asked for, and for all the spots near it together.
///
/// `CLIMB_WALK`: how far it may walk, in steps of `SUBSTEP`, looking for a way
/// out by a stair or a hop (`climbs_away`). A way that is there is found soon:
/// of the 4,400 nooks in the zone a player can stand in and leave (a spot every
/// half metre where the searches on the level are boxed in; most are on
/// Coldrun's stairs and among its cargo and stalls), half take under 600
/// steps, four take more than 6,000 and the longest 8,612 (measured
/// 2026-12-24). A spot with no way out is searched to its last corner by every
/// kind of stride, and the search for somewhere near to put the body then
/// asked the same of every spot in the same pocket: before there was an
/// allowance, one login on the town's worst spot held the whole world up for
/// two seconds. With nothing left to walk a spot has no way out by climbing,
/// and the body is put near by; a search that runs to the allowance's end
/// takes a sixteenth of a second, once. `obstacles_content.rs` holds the
/// number to the zone
/// (`the_search_for_a_way_out_reaches_every_nook_a_body_can_leave`): scenery
/// that makes a nook needing more than two thirds of it fails there, before a
/// player who could have left is moved.
///
/// `CLIMB_WALK_NEAR`: the same for the spots near together, where the body is
/// put when the spot asked for will not do: enough to find the stair a spot
/// near stands on (all but one in a hundred are found in 2,000 steps), and
/// never the search of one pocket over and over.
///
/// `STRAIGHT_TRIES`: how many spots the winding search finds no way out of may
/// still be tried by sixteen straight walks (`can_leave_at`'s other half, a
/// millisecond a spot among the town's clutter). The spots near a spot that
/// is boxed in are mostly boxed in with it.
pub const CLIMB_WALK: u32 = 16_000;
pub const CLIMB_WALK_NEAR: u32 = 2_000;
pub const STRAIGHT_TRIES: u32 = 4;

#[cfg(test)]
thread_local! {
    /// What the searches for a way out have spent on this thread, whatever
    /// allowance they drew on: the steps walked (`climbs_away`) and the spots
    /// tried by straight walks. The tests of the allowance read them.
    static SPENT: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

#[cfg(any(test, feature = "fuzzing"))]
thread_local! {
    /// How many times a way out of a solid has been looked for on this thread
    /// (`Obstacles::way_out`). The walk soak reads it: a body nothing has
    /// moved is not looked for twice.
    static WAYS_OUT: Cell<u32> = const { Cell::new(0) };
}

/// How many times a way out of a solid has been looked for on this thread.
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) fn ways_out_looked_for() -> u32 {
    WAYS_OUT.with(Cell::get)
}

/// What is left of a placement's allowance (`CLIMB_WALK`, `STRAIGHT_TRIES`).
struct Effort {
    walk: Cell<u32>,
    straight: Cell<u32>,
}

impl Effort {
    /// For the spot asked for.
    fn for_the_spot() -> Self {
        Self {
            walk: Cell::new(CLIMB_WALK),
            straight: Cell::new(STRAIGHT_TRIES),
        }
    }

    /// For all the spots near it together.
    fn for_spots_near() -> Self {
        Self {
            walk: Cell::new(CLIMB_WALK_NEAR),
            straight: Cell::new(STRAIGHT_TRIES),
        }
    }
}
/// A body pushed out to exactly its radius counts as free: this much overlap
/// is allowed when asking whether a point is free.
pub const FREE_SLACK: f32 = 0.001;
/// How many tops, each within a step of the last, `place` follows up to find
/// where a body put down comes to rest (the zone's tallest stack, the lookout
/// tors, has three tiers).
pub const PLACE_STEPS: usize = 16;
/// How far a step frees a body wedged between solids (`off_a_wedge`), and how
/// far one on foot that is still wedged is let go (`way_out`), metres.
pub const WEDGE_REACH: f32 = 1.2;
pub const WAY_OUT_REACH: f32 = 4.0;
/// The rings that room is looked for on: this far apart, and further out this
/// share of their own radius.
pub const WEDGE_RING_STEP: f32 = 0.1;
pub const WEDGE_RING_GROWTH: f32 = 0.15;
/// Half the obstacle file's millimetre: what a body in the air steps over is
/// asked with this to spare (`Span::over_floor`), so that a top exactly a step
/// up is one from the air as it is from the floor; and so is whether it is
/// under something, so that a head stopped at an underside is not in it by a
/// rounding.
pub const OVER_SLACK: f32 = 0.0005;
/// A piece of a step that ends further than this from where it aimed was
/// deflected.
pub const DEFLECT_EPS: f32 = 0.0001;
/// Past this many grid cells under a sight line, every prism is tested.
const SIGHT_CELL_LIMIT: i64 = 1024;

/// The heights a body fills, for the walking rule: from its feet to its
/// head (`BODY_HEIGHT` up), and how far over its feet the top of a floor may
/// be and still be stepped onto rather than stop it. A body on foot steps up
/// `STEP_UP`; a body in the air steps up nothing (it lands on a top it comes
/// down onto). `COLUMN` is the old rule, every solid a column of any height:
/// what a question that has no body in it asks (the content checks), and
/// what a feet height that is not a number gets.
///
/// `past_doors` asks a question as if every door stood open: whether a body
/// could leave a room it is put in, and which way a mob that opens doors would
/// go, also on the walk it takes in its head (`Entity::own_walk`). No step that
/// moves a body is ever taken with it.
///
/// The doors in `but` are wall to it whatever else it asks, and whether they
/// stand open or shut: the ones a mob that opens doors has found lead it
/// nowhere, or has gone through and does not turn back to. No player's span
/// names any.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub feet: f32,
    pub up: f32,
    pub past_doors: bool,
    pub but: ShutDoors,
}

/// A few doors, by id: the ones that are wall to a span (`Span::but`). The
/// newest are kept when there is no more room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutDoors {
    ids: [u16; ShutDoors::ROOM],
    len: u8,
}

impl ShutDoors {
    const ROOM: usize = 8;

    pub const NONE: ShutDoors = ShutDoors {
        ids: [0; ShutDoors::ROOM],
        len: 0,
    };

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn holds(&self, id: u16) -> bool {
        self.ids[..usize::from(self.len)].contains(&id)
    }

    /// These and `id`, the oldest of them dropped where there is no room.
    pub fn with(mut self, id: u16) -> Self {
        if self.holds(id) {
            return self;
        }
        self.ids.rotate_right(1);
        self.ids[0] = id;
        self.len = (self.len + 1).min(Self::ROOM as u8);
        self
    }
}

impl Span {
    pub const COLUMN: Span = Span {
        feet: f32::NEG_INFINITY,
        up: 0.0,
        past_doors: false,
        but: ShutDoors::NONE,
    };

    /// A body on foot standing at `feet`.
    pub fn on_foot(feet: f32) -> Self {
        Span {
            feet,
            up: STEP_UP,
            past_doors: false,
            but: ShutDoors::NONE,
        }
    }

    /// A body in the air with its feet at `feet`.
    pub fn in_air(feet: f32) -> Self {
        Span {
            feet,
            up: 0.0,
            past_doors: false,
            but: ShutDoors::NONE,
        }
    }

    /// A body in the air with its feet at `feet` over a floor at `floor`: what
    /// it would step over standing there is no wall to it on its way up from
    /// there or down to it. Asked as `in_air`, the treads beside a body that
    /// jumped on a stair became walls as its feet passed them, and closed it in
    /// between two steps (2026-12-23).
    pub fn over_floor(feet: f32, floor: f32) -> Self {
        let up = floor + STEP_UP - feet;
        Span {
            feet,
            up: if up > 0.0 { up + OVER_SLACK } else { 0.0 },
            past_doors: false,
            but: ShutDoors::NONE,
        }
    }

    /// The same body, asking as if every door stood open.
    pub fn past_doors(self) -> Self {
        Span {
            past_doors: true,
            ..self
        }
    }

    /// The same body, asking as if every door stood open but the ones in
    /// `but`, which are wall to it.
    pub fn past_doors_but(self, but: ShutDoors) -> Self {
        Span {
            past_doors: true,
            but,
            ..self
        }
    }

    /// The same body, to which the doors in `but` are wall, open or shut.
    pub fn walled_by(self, but: ShutDoors) -> Self {
        Span { but, ..self }
    }
}

/// A point on the ground plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct P2 {
    pub x: f32,
    pub z: f32,
}

impl P2 {
    pub fn new(x: f32, z: f32) -> Self {
        Self { x, z }
    }

    pub fn of(v: Vec3f) -> Self {
        Self { x: v.x, z: v.z }
    }

    fn is_finite(self) -> bool {
        self.x.is_finite() && self.z.is_finite()
    }

    fn sub(self, o: P2) -> P2 {
        P2::new(self.x - o.x, self.z - o.z)
    }

    fn dot(self, o: P2) -> f32 {
        self.x * o.x + self.z * o.z
    }

    fn dist2(self, o: P2) -> f32 {
        let d = self.sub(o);
        d.dot(d)
    }

    /// The distance to another point.
    pub fn dist_to(self, o: P2) -> f32 {
        self.dist2(o).sqrt()
    }
}

/// One solid, as the file holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Prism {
    pub flags: u8,
    pub base: f32,
    pub top: f32,
    pub sight_scale: f32,
    /// The outline, counter-clockwise (x to the right, z up).
    pub corners: Vec<P2>,
}

impl Prism {
    /// A box standing on axis-aligned ground: both flags, full sight.
    pub fn rect(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Self {
        Prism {
            flags: FLAG_WALK | FLAG_SIGHT,
            base,
            top,
            sight_scale: 1.0,
            corners: vec![
                P2::new(x0, z0),
                P2::new(x1, z0),
                P2::new(x1, z1),
                P2::new(x0, z1),
            ],
        }
    }

    /// A door's shut leaf standing on axis-aligned ground.
    pub fn door(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Self {
        Prism {
            flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND | FLAG_DOOR,
            ..Self::rect(x0, z0, x1, z1, base, top)
        }
    }

    /// A column of `sides` sides round a centre: both flags, full sight.
    pub fn round(cx: f32, cz: f32, radius: f32, sides: usize, base: f32, top: f32) -> Self {
        let corners = (0..sides)
            .map(|k| {
                let a = std::f32::consts::TAU * k as f32 / sides as f32;
                P2::new(cx + a.cos() * radius, cz + a.sin() * radius)
            })
            .collect();
        Prism {
            flags: FLAG_WALK | FLAG_SIGHT,
            base,
            top,
            sight_scale: 1.0,
            corners,
        }
    }
}

/// Where a step ends (`Obstacles::resolve`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resolved {
    pub x: f32,
    pub z: f32,
    /// Something turned the step aside or stopped it.
    pub deflected: bool,
}

/// Which doors stand open, one switch a door, all shut to begin with. The one
/// part of the obstacles that changes while a world runs, so each world has
/// its own (`tick::run` copies the obstacles it is given); only the tick's
/// door step writes them, on the same task that reads them, so no ordering is
/// needed between them. The second number counts every time one of them has
/// moved (`Obstacles::door_moves`).
#[derive(Debug, Default)]
struct DoorSwitches(Vec<AtomicBool>, AtomicU32);

impl Clone for DoorSwitches {
    fn clone(&self) -> Self {
        DoorSwitches(
            self.0
                .iter()
                .map(|open| AtomicBool::new(open.load(Ordering::Relaxed)))
                .collect(),
            AtomicU32::new(self.1.load(Ordering::Relaxed)),
        )
    }
}

/// A door as its shut leaf stands (`Obstacles::door`).
#[derive(Debug, Clone, Copy)]
pub struct Door {
    /// The middle of the shut leaf, at the height of its foot.
    pub middle: Vec3f,
    /// The height of the shut leaf's top.
    pub top: f32,
    /// The way through it: a level unit step square to the shut leaf.
    pub through: P2,
    /// Half the leaf's thickness, that way.
    pub thick: f32,
}

#[derive(Debug, Clone, Default)]
pub struct Obstacles {
    flags: Vec<u8>,
    base: Vec<f32>,
    top: Vec<f32>,
    scale: Vec<f32>,
    /// Where prism i's corners start in `pts`, and how many it has.
    first: Vec<usize>,
    count: Vec<usize>,
    pts: Vec<P2>,
    /// The box round prism i's outline: its lowest and its highest x and z.
    lo: Vec<P2>,
    hi: Vec<P2>,
    /// The corners drawn in towards the outline's middle by the prism's sight
    /// scale: what a line of sight is tested against.
    sight_pts: Vec<P2>,
    walk_cells: HashMap<(i32, i32), Vec<u32>>,
    sight_cells: HashMap<(i32, i32), Vec<u32>>,
    sight_all: Vec<u32>,
    walk_count: usize,
    /// The prism of each door, by door id: rising, so a prism's door is
    /// found by a search of it.
    doors: Vec<u32>,
    /// Each door as its shut leaf stands, by door id (`door`).
    door_at: Vec<Door>,
    open: DoorSwitches,
    hash_hex: String,
}

fn cell(v: f32) -> i32 {
    (v / CELL).floor() as i32
}

impl Obstacles {
    /// A world with nothing standing on it: what every test that brings no
    /// obstacles of its own runs on.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Obstacles from a list of prisms, each checked (`add`).
    pub fn from_prisms(prisms: &[Prism]) -> Result<Self, String> {
        let mut out = Self::default();
        for (i, p) in prisms.iter().enumerate() {
            out.add(p).map_err(|e| format!("prism {i}: {e}"))?;
        }
        Ok(out)
    }

    /// The file's bytes for a list of prisms (the exporter's format), for
    /// tests that need a file.
    pub fn encode(prisms: &[Prism]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&MAGIC.to_le_bytes());
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&(prisms.len() as u32).to_le_bytes());
        for p in prisms {
            let head = [
                f32::from(p.flags),
                p.base,
                p.top,
                p.sight_scale,
                p.corners.len() as f32,
            ];
            for v in head {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            for c in &p.corners {
                bytes.extend_from_slice(&c.x.to_le_bytes());
                bytes.extend_from_slice(&c.z.to_le_bytes());
            }
        }
        let digest = Sha256::digest(&bytes);
        bytes.extend_from_slice(&digest);
        bytes
    }

    /// The obstacles a file holds. Refused with a reason: a short or ragged
    /// file, the wrong magic or version, a hash that does not match (a hand
    /// edit), a prism that is not a finite convex counter-clockwise outline.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < HEADER_BYTES + HASH_BYTES
            || !(bytes.len() - HEADER_BYTES - HASH_BYTES).is_multiple_of(4)
        {
            return Err(format!("{} bytes is not a whole file", bytes.len()));
        }
        let word = |at: usize| -> u32 {
            let mut b = [0u8; 4];
            b.copy_from_slice(&bytes[at..at + 4]);
            u32::from_le_bytes(b)
        };
        // Version 1 had no standable solids and version 2 no doors; their
        // prisms mean the same now.
        if word(0) != MAGIC || !(1..=VERSION).contains(&word(4)) {
            return Err("wrong magic or version".into());
        }
        let body_end = bytes.len() - HASH_BYTES;
        let digest = Sha256::digest(&bytes[..body_end]);
        if digest.as_slice() != &bytes[body_end..] {
            return Err(
                "the file does not match its own hash (edited by hand, or cut short)".into(),
            );
        }
        let floats: Vec<f32> = bytes[HEADER_BYTES..body_end]
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let mut out = Self::default();
        let mut i = 0;
        while i < floats.len() {
            if i + 5 > floats.len() {
                return Err("the file ends inside a prism".into());
            }
            let n = floats[i + 4];
            if !((3.0..=4096.0).contains(&n) && n.fract() == 0.0) {
                return Err(format!("prism {} has {n} corners", out.len()));
            }
            let n = n as usize;
            if i + 5 + 2 * n > floats.len() {
                return Err("the file ends inside a prism".into());
            }
            let flags = floats[i];
            if !(flags.fract() == 0.0 && (1.0..=15.0).contains(&flags)) {
                return Err(format!("prism {} has flags {flags}", out.len()));
            }
            let prism = Prism {
                flags: flags as u8,
                base: floats[i + 1],
                top: floats[i + 2],
                sight_scale: floats[i + 3],
                corners: floats[i + 5..i + 5 + 2 * n]
                    .chunks_exact(2)
                    .map(|c| P2::new(c[0], c[1]))
                    .collect(),
            };
            let index = out.len();
            out.add(&prism).map_err(|e| format!("prism {index}: {e}"))?;
            i += 5 + 2 * n;
        }
        if out.len() != word(8) as usize {
            return Err(format!(
                "the file declares {} prisms and holds {}",
                word(8),
                out.len()
            ));
        }
        out.hash_hex = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
        Ok(out)
    }

    /// Add one prism, checked: finite numbers, a top above its base, a sight
    /// scale in (0, 1], at least three corners that turn left all the way
    /// round (convex, counter-clockwise; a millimetre's rounding is forgiven).
    pub fn add(&mut self, p: &Prism) -> Result<(), String> {
        const ALL: u8 = FLAG_WALK | FLAG_SIGHT | FLAG_STAND | FLAG_DOOR;
        if p.flags == 0
            || p.flags & !ALL != 0
            || (p.flags & FLAG_STAND != 0 && p.flags & FLAG_WALK == 0)
            || (p.flags & FLAG_DOOR != 0 && p.flags != ALL)
        {
            return Err(format!("flags {}", p.flags));
        }
        if p.flags & FLAG_DOOR != 0 && self.doors.len() > usize::from(u16::MAX) {
            return Err("more doors than a door id can count".into());
        }
        if !(p.base.is_finite() && p.top.is_finite() && p.top >= p.base) {
            return Err(format!("base {} and top {}", p.base, p.top));
        }
        if !(p.sight_scale > 0.0 && p.sight_scale <= 1.0) {
            return Err(format!("sight scale {}", p.sight_scale));
        }
        let n = p.corners.len();
        if n < 3 {
            return Err(format!("{n} corners"));
        }
        if p.corners.iter().any(|c| !c.is_finite()) {
            return Err("a corner is not finite".into());
        }
        let mut twice_area = 0.0f64;
        for k in 0..n {
            let a = p.corners[k];
            let b = p.corners[(k + 1) % n];
            let c = p.corners[(k + 2) % n];
            twice_area += f64::from(a.x) * f64::from(b.z) - f64::from(b.x) * f64::from(a.z);
            let turn = (f64::from(b.x) - f64::from(a.x)) * (f64::from(c.z) - f64::from(a.z))
                - (f64::from(b.z) - f64::from(a.z)) * (f64::from(c.x) - f64::from(a.x));
            let reach = f64::from(a.dist2(b).max(b.dist2(c)).sqrt());
            if turn < -0.002 * reach {
                return Err("the outline is not convex and counter-clockwise".into());
            }
        }
        if twice_area <= 0.0 {
            return Err("the outline has no area or runs clockwise".into());
        }

        let index = self.flags.len() as u32;
        self.flags.push(p.flags);
        self.base.push(p.base);
        self.top.push(p.top);
        self.scale.push(p.sight_scale);
        self.first.push(self.pts.len());
        self.count.push(n);
        let (mut lo, mut hi) = (
            P2::new(f32::INFINITY, f32::INFINITY),
            P2::new(f32::NEG_INFINITY, f32::NEG_INFINITY),
        );
        let mut mid = P2::new(0.0, 0.0);
        for c in &p.corners {
            lo = P2::new(lo.x.min(c.x), lo.z.min(c.z));
            hi = P2::new(hi.x.max(c.x), hi.z.max(c.z));
            mid = P2::new(mid.x + c.x, mid.z + c.z);
        }
        self.lo.push(lo);
        self.hi.push(hi);
        mid = P2::new(mid.x / n as f32, mid.z / n as f32);
        for c in &p.corners {
            self.pts.push(*c);
            self.sight_pts.push(P2::new(
                mid.x + (c.x - mid.x) * p.sight_scale,
                mid.z + (c.z - mid.z) * p.sight_scale,
            ));
        }
        for cz in cell(lo.z)..=cell(hi.z) {
            for cx in cell(lo.x)..=cell(hi.x) {
                if p.flags & FLAG_WALK != 0 {
                    self.walk_cells.entry((cx, cz)).or_default().push(index);
                }
                if p.flags & FLAG_SIGHT != 0 {
                    self.sight_cells.entry((cx, cz)).or_default().push(index);
                }
            }
        }
        if p.flags & FLAG_WALK != 0 {
            self.walk_count += 1;
        }
        if p.flags & FLAG_SIGHT != 0 {
            self.sight_all.push(index);
        }
        if p.flags & FLAG_DOOR != 0 {
            self.doors.push(index);
            self.open.0.push(AtomicBool::new(false));
            self.door_at.push(self.leaf_of(index));
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.flags.len()
    }

    pub fn is_empty(&self) -> bool {
        self.flags.is_empty()
    }

    /// How many prisms stand in a body's way.
    pub fn walk_count(&self) -> usize {
        self.walk_count
    }

    /// The first twelve hex digits of the file's SHA-256 (empty for obstacles
    /// that came from no file).
    pub fn hash_hex(&self) -> &str {
        &self.hash_hex
    }

    /// One line for the boot log.
    pub fn describe(&self) -> String {
        format!(
            "{} prisms ({} walk, {} sight, {} doors), hash {}",
            self.len(),
            self.walk_count,
            self.sight_all.len(),
            self.doors.len(),
            if self.hash_hex.is_empty() {
                "none"
            } else {
                &self.hash_hex
            }
        )
    }

    /// Prism i as it was added.
    pub fn prism(&self, i: usize) -> Option<Prism> {
        let first = *self.first.get(i)?;
        let n = *self.count.get(i)?;
        Some(Prism {
            flags: self.flags[i],
            base: self.base[i],
            top: self.top[i],
            sight_scale: self.scale[i],
            corners: self.pts[first..first + n].to_vec(),
        })
    }

    pub fn door_count(&self) -> usize {
        self.doors.len()
    }

    /// Door `id` as its shut leaf stands, or `None` for an id no door has.
    pub fn door(&self, id: u16) -> Option<Door> {
        self.door_at.get(usize::from(id)).copied()
    }

    /// The doors whose leaves' middles are within `reach` of `p` over the
    /// ground, each with its id.
    pub fn doors_near(&self, p: P2, reach: f32) -> impl Iterator<Item = (u16, &Door)> {
        let within = reach * reach;
        self.door_at
            .iter()
            .enumerate()
            .filter(move |(_, door)| {
                let (dx, dz) = (door.middle.x - p.x, door.middle.z - p.z);
                dx * dx + dz * dz <= within
            })
            .map(|(id, door)| (id as u16, door))
    }

    /// The door whose leaf prism `i` is, as that leaf stands shut.
    fn leaf_of(&self, i: u32) -> Door {
        let corners = self.corners(i);
        // The leaf is far wider than it is thick: square to its longest edge
        // is the way through it.
        let mut middle = P2::new(0.0, 0.0);
        let mut longest = P2::new(1.0, 0.0);
        let mut a = corners[corners.len() - 1];
        for &b in corners {
            middle = P2::new(middle.x + b.x, middle.z + b.z);
            let e = b.sub(a);
            if e.dot(e) > longest.dot(longest) {
                longest = e;
            }
            a = b;
        }
        let n = corners.len() as f32;
        let length = longest.dot(longest).sqrt();
        let middle = P2::new(middle.x / n, middle.z / n);
        let through = P2::new(longest.z / length, -longest.x / length);
        let thick = corners
            .iter()
            .map(|c| c.sub(middle).dot(through).abs())
            .fold(0.0, f32::max);
        let i = i as usize;
        Door {
            middle: Vec3f {
                x: middle.x,
                y: self.base[i],
                z: middle.z,
            },
            top: self.top[i],
            through,
            thick,
        }
    }

    /// Whether door `id` stands open (never, for an id no door has).
    pub fn is_open(&self, id: u16) -> bool {
        self.open
            .0
            .get(usize::from(id))
            .is_some_and(|open| open.load(Ordering::Relaxed))
    }

    /// Open or shut door `id`; true when that changed it. The rules for when
    /// a door may move are the door step's (`tick/doors.rs`), never here.
    pub fn set_open(&self, id: u16, open: bool) -> bool {
        let moved = self
            .open
            .0
            .get(usize::from(id))
            .is_some_and(|switch| switch.swap(open, Ordering::Relaxed) != open);
        if moved {
            self.open.1.fetch_add(1, Ordering::Relaxed);
        }
        moved
    }

    /// How many times a door has opened or shut since this world began: what
    /// stands in a body's way is the same for as long as this number is.
    /// (It wraps after four thousand million moves, harmlessly: whoever
    /// keeps it only asks whether it is the number it was.)
    pub fn door_moves(&self) -> u32 {
        self.open.1.load(Ordering::Relaxed)
    }

    /// The doors standing open, by id.
    pub fn open_doors(&self) -> Vec<u16> {
        (0..self.doors.len() as u16)
            .filter(|&id| self.is_open(id))
            .collect()
    }

    /// Whether prism `i` is the leaf of a door that stands open, and so is not
    /// there.
    fn is_open_leaf(&self, i: u32) -> bool {
        self.flags[i as usize] & FLAG_DOOR != 0
            && self
                .doors
                .binary_search(&i)
                .is_ok_and(|id| self.is_open(id as u16))
    }

    /// Whether prism `i` is the leaf of one of the doors in `but`.
    fn left_shut(&self, i: u32, but: ShutDoors) -> bool {
        !but.is_empty()
            && self
                .doors
                .binary_search(&i)
                .is_ok_and(|id| but.holds(id as u16))
    }

    /// Whether door `id`'s leaf, shut, would touch a body of `radius` anywhere
    /// on its way from `a` to `b` with its feet at `feet`.
    pub fn leaf_meets(&self, id: u16, a: P2, b: P2, feet: f32, radius: f32) -> bool {
        let Some(&i) = self.doors.get(usize::from(id)) else {
            return false;
        };
        let k = i as usize;
        self.base[k] < feet + BODY_HEIGHT
            && self.top[k] > feet
            && self.segment_gap(i, a, b) < radius - FREE_SLACK
    }

    /// The doors whose leaf, shut, would touch a body of `radius` standing at
    /// `p` with its feet at `feet` (`leaf_meets`), lowest id first, however
    /// each stands now. They are found through the grid of what stands near
    /// `p`, so none is passed over for being far from where it was looked
    /// for: what the walk over a route map asks of a place, where the making
    /// looked only at the doors near its tile (`routes::make::places`).
    pub fn doorways_at(&self, p: P2, feet: f32, radius: f32) -> Vec<u16> {
        if self.doors.is_empty() || !(p.is_finite() && feet.is_finite() && radius.is_finite()) {
            return Vec::new();
        }
        let mut found: Vec<u16> = self
            .walk_near(p, radius)
            .into_iter()
            .filter(|&i| self.flags[i as usize] & FLAG_DOOR != 0)
            .filter_map(|i| self.doors.binary_search(&i).ok())
            .map(|id| id as u16)
            .filter(|&id| self.leaf_meets(id, p, p, feet, radius))
            .collect();
        found.sort_unstable();
        found
    }

    /// Whether a body of `radius` standing at `p` with its feet at `feet` is in
    /// a doorway: the leaf of some door, shut, would touch it there
    /// (`leaf_meets`), whether that door stands open or shut now. Doors are the
    /// one thing among the solids that moves, so what is asked of a place that
    /// must answer the same later (where a vehicle sets a body down:
    /// `vehicles::landing_spot`) is asked only of places in no doorway.
    pub fn in_doorway(&self, p: P2, feet: f32, radius: f32) -> bool {
        if self.doors.is_empty() || !(p.is_finite() && feet.is_finite() && radius.is_finite()) {
            return false;
        }
        self.walk_near(p, radius).into_iter().any(|i| {
            let k = i as usize;
            self.flags[k] & FLAG_DOOR != 0
                && self.base[k] < feet + BODY_HEIGHT
                && self.top[k] > feet
                && self.blocks(i, p, radius - FREE_SLACK)
        })
    }

    /// Whether nothing that is stood on is over any part of a body of
    /// `radius` at `p` above `ground`: no top of a standable solid, and no
    /// door's leaf either, open or shut. What a vehicle asks of a place before
    /// it sets a body down there (`vehicles::landing_spot`). Asked of the
    /// body's whole width and not of the point under its middle: between the
    /// two halves of a roof there can be a crack of sky a point fits through
    /// and a body does not, and the ground under it is the inside of a house.
    /// And asked of a leaf however it stands, so that what a place answers
    /// does not change when a door moves (a leaf hung over open ground, at the
    /// top of an outside stair, is over the ground below it either way).
    pub fn bare_over(&self, p: P2, ground: f32, radius: f32) -> bool {
        if !(p.is_finite() && ground.is_finite() && radius.is_finite()) {
            return false;
        }
        !self.walk_near(p, radius).into_iter().any(|i| {
            let k = i as usize;
            self.flags[k] & FLAG_STAND != 0
                && self.top[k] > ground
                && self.blocks(i, p, radius - FREE_SLACK)
        })
    }

    /// The first shut door whose leaf stops a body filling `span` that goes
    /// straight from `a` to `b`, if one does. None of those `span` leaves
    /// shut whatever else it asks (`Span::but`): they are wall, and no door
    /// to whoever asks.
    pub fn shut_door_between(&self, a: P2, b: P2, radius: f32, span: Span) -> Option<u16> {
        if self.doors.is_empty() || !(a.is_finite() && b.is_finite()) {
            return None;
        }
        self.gather(
            &self.walk_cells,
            a.x.min(b.x) - radius,
            a.z.min(b.z) - radius,
            a.x.max(b.x) + radius,
            a.z.max(b.z) + radius,
        )
        .into_iter()
        .filter(|&i| {
            self.flags[i as usize] & FLAG_DOOR != 0
                && self.meets(i, span)
                && !self.left_shut(i, span.but)
        })
        .find(|&i| self.segment_gap(i, a, b) < radius - FREE_SLACK)
        .and_then(|i| self.doors.binary_search(&i).ok())
        .map(|id| id as u16)
    }

    fn corners(&self, i: u32) -> &[P2] {
        let i = i as usize;
        &self.pts[self.first[i]..self.first[i] + self.count[i]]
    }

    fn sight_corners(&self, i: u32) -> &[P2] {
        let i = i as usize;
        &self.sight_pts[self.first[i]..self.first[i] + self.count[i]]
    }

    /// The prisms of `cells` whose outline's box touches the box from (x0, z0)
    /// to (x1, z1), lowest index first, each once.
    fn gather(
        &self,
        cells: &HashMap<(i32, i32), Vec<u32>>,
        x0: f32,
        z0: f32,
        x1: f32,
        z1: f32,
    ) -> Vec<u32> {
        let mut found: Vec<u32> = Vec::new();
        for cz in cell(z0)..=cell(z1) {
            for cx in cell(x0)..=cell(x1) {
                if let Some(held) = cells.get(&(cx, cz)) {
                    found.extend(held.iter().filter(|&&i| {
                        let (lo, hi) = (self.lo[i as usize], self.hi[i as usize]);
                        hi.x >= x0 && hi.z >= z0 && lo.x <= x1 && lo.z <= z1
                    }));
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// The walk prisms whose outline comes within `reach` of `p`, lowest
    /// index first.
    fn walk_near(&self, p: P2, reach: f32) -> Vec<u32> {
        if self.walk_count == 0 {
            return Vec::new();
        }
        self.gather(
            &self.walk_cells,
            p.x - reach,
            p.z - reach,
            p.x + reach,
            p.z + reach,
        )
    }

    /// The walk prisms near `p` (`walk_near`) that stand in the way of a body
    /// filling `span` (`meets`).
    fn walk_near_span(&self, p: P2, reach: f32, span: Span) -> Vec<u32> {
        let mut near = self.walk_near(p, reach);
        near.retain(|&i| self.meets(i, span));
        near
    }

    /// Whether prism `i` stands in the way of a body filling `span`. Its
    /// underside must be below the body's head (a body walks under a deck or
    /// an arch). A standable solid then stops it only where its top is over
    /// the body's feet by more than the body steps up (`span.up`): a deck it
    /// stands on, or steps onto, is no wall. A solid that is no floor is a
    /// column from its underside up, however high the body is: nothing is
    /// walked over that cannot be stood on. Every prism meets a `COLUMN`
    /// span (or one whose numbers are not numbers). The leaf of a door that
    /// stands open meets nothing, and no leaf meets a span that asks past the
    /// doors; but the leaf of a door that is wall to the span (`Span::but`)
    /// meets it as a wall does, open or shut.
    fn meets(&self, i: u32, span: Span) -> bool {
        if self.flags[i as usize] & FLAG_DOOR != 0
            && !self.left_shut(i, span.but)
            && (span.past_doors || self.is_open_leaf(i))
        {
            return false;
        }
        if !(span.feet.is_finite() && span.up.is_finite()) {
            return true;
        }
        let i = i as usize;
        if self.base[i] >= span.feet + BODY_HEIGHT - OVER_SLACK {
            return false;
        }
        self.flags[i] & FLAG_STAND == 0 || self.top[i] > span.feet + span.up
    }

    /// The highest top of a standable prism whose outline holds `p`, no
    /// higher than `max_y`: the floor a body over `p` could be standing on,
    /// besides the ground (`Terrain::support`). `None` where there is none,
    /// and for a point or a height that is not a number.
    pub fn stand_top(&self, p: P2, max_y: f32) -> Option<f32> {
        if !(p.is_finite() && max_y.is_finite()) {
            return None;
        }
        let mut best: Option<f32> = None;
        for i in self.walk_near(p, 0.0) {
            let k = i as usize;
            if self.flags[k] & FLAG_STAND == 0
                || self.top[k] > max_y
                || !self.holds(i, p)
                || self.is_open_leaf(i)
            {
                continue;
            }
            if best.is_none_or(|b| self.top[k] > b) {
                best = Some(self.top[k]);
            }
        }
        best
    }

    /// The highest top of a standable prism that any part of a body of
    /// `radius` at `p` is over, no higher than `max_y`: what holds a body up
    /// by its edge, where a rule keeps one up on a thing until no part of it
    /// is over that thing (a deck's: `decks.rs`). "Over" is `is_free_at`'s
    /// overlap (`FREE_SLACK` of it is none), so the two never disagree about
    /// a body that only touches. `None` where there is none.
    pub fn top_under(&self, p: P2, radius: f32, max_y: f32) -> Option<f32> {
        if !(p.is_finite() && max_y.is_finite() && radius.is_finite()) {
            return None;
        }
        let mut best: Option<f32> = None;
        for i in self.walk_near(p, radius) {
            let k = i as usize;
            if self.flags[k] & FLAG_STAND == 0
                || self.top[k] > max_y
                || !self.blocks(i, p, radius - FREE_SLACK)
                || self.is_open_leaf(i)
            {
                continue;
            }
            if best.is_none_or(|b| self.top[k] > b) {
                best = Some(self.top[k]);
            }
        }
        best
    }

    /// The lowest underside of a walk prism over any part of a body of
    /// `radius` at `p`, whose underside is above `above`: the ceiling over
    /// the body (a jump stops under it, and a head never comes up into the
    /// edge of a deck). An underside exactly at `above` counts, or the hair
    /// under it that `meets` allows. `None` where nothing hangs over the body.
    pub fn ceiling(&self, p: P2, radius: f32, above: f32) -> Option<f32> {
        if !(p.is_finite() && above.is_finite() && radius.is_finite()) {
            return None;
        }
        let mut best: Option<f32> = None;
        for i in self.walk_near(p, radius) {
            let k = i as usize;
            if self.base[k] < above - OVER_SLACK
                || !self.blocks(i, p, radius)
                || self.is_open_leaf(i)
            {
                continue;
            }
            if best.is_none_or(|b| self.base[k] < b) {
                best = Some(self.base[k]);
            }
        }
        best
    }

    /// Whether prism `i`'s outline holds the point (its edge included).
    fn holds(&self, i: u32, q: P2) -> bool {
        let corners = self.corners(i);
        let mut p = corners[corners.len() - 1];
        for &c in corners {
            let e = c.sub(p);
            if q.sub(p).dot(P2::new(e.z, -e.x)) > 0.0 {
                return false;
            }
            p = c;
        }
        true
    }

    /// Where `p` ends up after prism `i` has had its say: `p` itself when the
    /// body (a circle of `radius` round p) is clear of the outline, otherwise
    /// p moved out the shortest way until it only touches.
    fn push_from(&self, i: u32, p: P2, radius: f32) -> P2 {
        let corners = self.corners(i);
        let mut inside = true;
        // For a centre inside the outline: the edge it is least far behind.
        let mut best_d = f32::NEG_INFINITY;
        let mut best_n = P2::new(0.0, 0.0);
        // For a centre outside it: the nearest point of the outline.
        let mut near_d2 = f32::INFINITY;
        let mut near = P2::new(0.0, 0.0);
        let mut a = corners[corners.len() - 1];
        for &b in corners {
            let e = b.sub(a);
            let length = e.dot(e).sqrt();
            if length > 0.0 {
                // The outline runs counter-clockwise, so this points out of it.
                let normal = P2::new(e.z / length, -e.x / length);
                let d = p.sub(a).dot(normal);
                if d > 0.0 {
                    inside = false;
                }
                if d > best_d {
                    best_d = d;
                    best_n = normal;
                }
                let t = (p.sub(a).dot(e) / (length * length)).clamp(0.0, 1.0);
                let q = P2::new(a.x + e.x * t, a.z + e.z * t);
                let d2 = p.dist2(q);
                if d2 < near_d2 {
                    near_d2 = d2;
                    near = q;
                }
            }
            a = b;
        }
        if inside {
            let push = radius - best_d;
            return P2::new(p.x + best_n.x * push, p.z + best_n.z * push);
        }
        if near_d2 >= radius * radius {
            return p;
        }
        let dist = near_d2.sqrt();
        if dist < 0.000_001 {
            return P2::new(p.x + best_n.x * radius, p.z + best_n.z * radius);
        }
        let k = radius / dist;
        P2::new(near.x + (p.x - near.x) * k, near.z + (p.z - near.z) * k)
    }

    fn blocks(&self, i: u32, p: P2, radius: f32) -> bool {
        let corners = self.corners(i);
        let mut inside = true;
        let mut near_d2 = f32::INFINITY;
        let mut a = corners[corners.len() - 1];
        for &b in corners {
            let e = b.sub(a);
            let length2 = e.dot(e);
            if length2 > 0.0 {
                if p.sub(a).dot(P2::new(e.z, -e.x)) > 0.0 {
                    inside = false;
                }
                let t = (p.sub(a).dot(e) / length2).clamp(0.0, 1.0);
                near_d2 = near_d2.min(p.dist2(P2::new(a.x + e.x * t, a.z + e.z * t)));
            }
            a = b;
        }
        inside || near_d2 < radius * radius
    }

    /// Whether a body of `radius` at `p` touches no walk prism (`FREE_SLACK`
    /// of overlap allowed: a body pushed out to exactly its radius is free).
    /// A point that is not finite is never free.
    pub fn is_free(&self, p: P2, radius: f32) -> bool {
        self.is_free_at(p, radius, Span::COLUMN)
    }

    /// `is_free` for a body filling `span`: only the solids that meet it.
    pub fn is_free_at(&self, p: P2, radius: f32, span: Span) -> bool {
        if !p.is_finite() {
            return false;
        }
        self.walk_near_span(p, radius, span)
            .into_iter()
            .all(|i| !self.blocks(i, p, radius - FREE_SLACK))
    }

    /// `p` after every nearby prism has pushed it, up to `passes` times over.
    fn settle(&self, mut p: P2, radius: f32, passes: usize, span: Span) -> P2 {
        for _ in 0..passes {
            let mut moved = false;
            for i in self.walk_near_span(p, radius, span) {
                let q = self.push_from(i, p, radius);
                if q != p {
                    moved = true;
                    p = q;
                }
            }
            if !moved {
                break;
            }
        }
        p
    }

    /// `p` pushed clear of the solids near it that meet `span`: the push a
    /// step's pieces use (`settle`), as far as the overlap and no further. Not
    /// a placement search (`clear_of_at`), which looks round in rings and can
    /// carry a body metres.
    pub fn pushed_clear_at(&self, p: P2, radius: f32, span: Span) -> P2 {
        self.settle(p, radius, PASSES, span)
    }

    /// One step of a body of `radius` from `from` towards `to`: where it
    /// ends, and whether anything turned it aside or stopped it. With nothing
    /// near the step, the step is taken whole and `to` comes back untouched.
    pub fn resolve(&self, from: P2, to: P2, radius: f32) -> Resolved {
        self.resolve_at(from, to, radius, Span::COLUMN)
    }

    /// `resolve` for a body filling `span`: a solid whose span does not meet
    /// the body's is no wall to it (a floor it steps onto, a deck it walks
    /// under, a rock below the deck it stands on).
    pub fn resolve_at(&self, from: P2, to: P2, radius: f32, span: Span) -> Resolved {
        let stay = |deflected| Resolved {
            x: from.x,
            z: from.z,
            deflected,
        };
        if !(from.is_finite() && to.is_finite() && radius.is_finite()) {
            return stay(false);
        }
        if self.walk_count == 0
            || self
                .gather(
                    &self.walk_cells,
                    from.x.min(to.x) - radius,
                    from.z.min(to.z) - radius,
                    from.x.max(to.x) + radius,
                    from.z.max(to.z) + radius,
                )
                .is_empty()
        {
            return Resolved {
                x: to.x,
                z: to.z,
                deflected: false,
            };
        }
        if !self.is_free_at(from, radius, span) {
            // Overlapping something: the step is spent getting out. By a
            // graze, the way it came in; wedged, to the nearest room beside
            // it. One with neither stays, and whoever moves it decides what
            // becomes of it: a body on foot is let out (`way_out`), one in the
            // air falls on.
            let out = self
                .off_a_graze(from, radius, span)
                .or_else(|| self.off_a_wedge(from, radius, span, WEDGE_REACH));
            return match out {
                Some(out) => Resolved {
                    x: out.x,
                    z: out.z,
                    deflected: true,
                },
                None => stay(true),
            };
        }
        let whole = to.sub(from);
        let length = whole.dot(whole).sqrt();
        if length == 0.0 {
            return stay(false);
        }
        let pieces = (length / SUBSTEP).floor() as usize + 1;
        let piece = P2::new(whole.x / pieces as f32, whole.z / pieces as f32);
        let furthest = length / pieces as f32 * PIECE_STRETCH + 2.0 * FREE_SLACK;
        let mut p = from;
        let mut deflected = false;
        for _ in 0..pieces {
            let want = P2::new(p.x + piece.x, p.z + piece.z);
            let got = self.settle(want, radius, PASSES, span);
            if !self.is_free_at(got, radius, span) || got.dist2(p) > furthest * furthest {
                return Resolved {
                    x: p.x,
                    z: p.z,
                    deflected: true,
                };
            }
            if got.dist2(want) > DEFLECT_EPS * DEFLECT_EPS {
                deflected = true;
            }
            p = got;
        }
        // Pieces each turned by less than `DEFLECT_EPS` can add up: a long
        // step nearly along a wall (a slide down a face beside a rock) ends
        // short of a target that lies inside the solid, with no one piece
        // counted as turned. A caller takes the target as it stands when
        // nothing turned the step, so a target that is not free means the
        // step was turned (the walk fuzz's find, 2026-12-09: a falling body
        // ended 2.4 mm inside a rock after a 2.9 m slide along its side).
        if !deflected && !self.is_free_at(to, radius, span) {
            deflected = true;
        }
        Resolved {
            x: p.x,
            z: p.z,
            deflected,
        }
    }

    /// `p` pushed clear of solids it only grazes: its middle is outside every
    /// one of them, and the push is no further than the body's radius, so it
    /// ends on the side it is on (the far side of the thinnest wall is further
    /// than that). `None` for a body with its middle inside something, or one
    /// the push does not free.
    fn off_a_graze(&self, p: P2, radius: f32, span: Span) -> Option<P2> {
        if self
            .walk_near_span(p, radius, span)
            .into_iter()
            .any(|i| self.holds(i, p))
        {
            return None;
        }
        let q = self.settle(p, radius, PASSES, span);
        (q.dist2(p) <= radius * radius && self.is_free_at(q, radius, span)).then_some(q)
    }

    /// The nearest place to `p` a body wedged between solids has room, within
    /// `reach` of it and a radius more: points on widening rings, each pushed
    /// clear of what it grazes. The straight line there goes through nothing the
    /// body is wedged against but a solid its middle is already in, and keeps
    /// the body's width from everything else: a way its own feet could take.
    /// The placement search (`clear_of_at`) looks for ground to walk away over,
    /// wherever that is: it put a body wedged on a stair out in the street,
    /// through the wall of the house (2026-12-23).
    fn off_a_wedge(&self, p: P2, radius: f32, span: Span, reach: f32) -> Option<P2> {
        let near = self.walk_near_span(p, reach + 2.0 * radius, span);
        let furthest = (reach + radius) * (reach + radius);
        let mut r = 0.0f32;
        while r < reach {
            r += WEDGE_RING_STEP.max(r * WEDGE_RING_GROWTH);
            for (sx, sz) in CLEAR_SPOKES {
                let on_it = P2::new(p.x + sx * r, p.z + sz * r);
                let c = self.settle(on_it, radius, PASSES, span);
                if c.dist2(p) <= furthest
                    && self.is_free_at(c, radius, span)
                    && self.straight_way(&near, p, c, radius)
                {
                    return Some(c);
                }
            }
        }
        None
    }

    /// Whether the straight line from `p`, where a body may be wedged, to `c` goes
    /// through nothing among `near` it is wedged against but a solid its middle is
    /// already in, and keeps the body's width from the rest.
    fn straight_way(&self, near: &[u32], p: P2, c: P2, radius: f32) -> bool {
        near.iter().all(|&i| {
            let gap = self.segment_gap(i, p, c);
            if self.blocks(i, p, radius - FREE_SLACK) {
                gap > 0.0 || self.holds(i, p)
            } else {
                gap >= radius - FREE_SLACK
            }
        })
    }

    /// Where a body on foot at `pos` that no step frees is let go: the nearest
    /// room a straight way leads to (`off_a_wedge`, looking further), on ground
    /// no more than a step up, else where a body can be put (`place`).
    pub fn way_out(&self, terrain: &super::terrain::Terrain, pos: Vec3f) -> Vec3f {
        #[cfg(any(test, feature = "fuzzing"))]
        WAYS_OUT.with(|n| n.set(n.get().wrapping_add(1)));
        let span = Span::on_foot(pos.y);
        self.off_a_wedge(P2::of(pos), BODY_RADIUS, span, WAY_OUT_REACH)
            .map(|q| Vec3f {
                x: q.x,
                y: terrain.support(q.x, q.z, pos.y, STEP_UP),
                z: q.z,
            })
            .filter(|q| q.y <= pos.y + STEP_UP && !terrain.leaves_plate(pos, q.x, q.z))
            .unwrap_or_else(|| {
                let put = self.place(terrain, pos);
                if terrain.leaves_plate(pos, put.x, put.z) {
                    let (x, z) = terrain.hold_to_plate(pos, put.x, put.z);
                    return terrain.support_vec(Vec3f { x, z, ..pos }, STEP_UP);
                }
                put
            })
    }

    /// Where a body at `p` filling `span` has room: there, or at the end of a
    /// push off what it only grazes. `None` where it does not fit.
    pub fn room_at(&self, p: P2, radius: f32, span: Span) -> Option<P2> {
        if self.is_free_at(p, radius, span) {
            return Some(p);
        }
        self.off_a_graze(p, radius, span)
    }

    /// The tops under a body of `radius` at `p`, its rim counted, that a body can
    /// stand on: those higher than `over` and no higher than `highest`, the
    /// highest first (`Terrain::body_floor` asks which of them holds it up).
    pub fn rim_tops(&self, p: P2, radius: f32, over: f32, highest: f32) -> Vec<f32> {
        if !(p.is_finite() && over.is_finite() && highest.is_finite()) {
            return Vec::new();
        }
        let mut tops: Vec<f32> = self
            .walk_near(p, radius)
            .into_iter()
            .filter(|&i| {
                let k = i as usize;
                self.flags[k] & FLAG_STAND != 0
                    && self.top[k] > over
                    && self.top[k] <= highest
                    && !self.is_open_leaf(i)
                    && self.blocks(i, p, radius - FREE_SLACK)
            })
            .map(|i| self.top[i as usize])
            .collect();
        tops.sort_unstable_by(|a, b| b.total_cmp(a));
        tops.dedup();
        tops
    }

    /// Whether a body standing free at `p` can walk away from it: a walk of
    /// `ESCAPE_REACH` in one of the ring directions ends `ESCAPE_NEED` or more
    /// from `p`, or a winding one gets as far (`winds_away`). False in a gap
    /// closed all round by solids. Every door counts as open: a body in a room
    /// can open its door, and is not moved out of the room because it is shut.
    pub fn can_leave(&self, p: P2, radius: f32) -> bool {
        self.can_leave_at(p, radius, Span::COLUMN)
    }

    /// `can_leave` for a body filling `span`.
    pub fn can_leave_at(&self, p: P2, radius: f32, span: Span) -> bool {
        let span = span.past_doors();
        if self
            .walk_near_span(p, radius + ESCAPE_REACH, span)
            .is_empty()
        {
            return true;
        }
        // The winding search first: it is the cheaper of the two by far, and
        // most places that are left are left by it too.
        self.winds_away(p, radius, span) || self.walks_straight_away(p, radius, span)
    }

    /// `can_leave_at` for a placement, which weighs many spots: the straight
    /// walks are tried only while `effort` has tries left.
    fn can_leave_within(&self, p: P2, radius: f32, span: Span, effort: &Effort) -> bool {
        let span = span.past_doors();
        if self
            .walk_near_span(p, radius + ESCAPE_REACH, span)
            .is_empty()
            || self.winds_away(p, radius, span)
        {
            return true;
        }
        let Some(rest) = effort.straight.get().checked_sub(1) else {
            return false;
        };
        effort.straight.set(rest);
        #[cfg(test)]
        SPENT.with(|s| s.set((s.get().0, s.get().1 + 1)));
        self.walks_straight_away(p, radius, span)
    }

    /// Whether a walk of `ESCAPE_REACH` in one of the ring directions ends
    /// `ESCAPE_NEED` or more from `p` (`span` already past the doors).
    fn walks_straight_away(&self, p: P2, radius: f32, span: Span) -> bool {
        CLEAR_SPOKES.iter().any(|(sx, sz)| {
            let to = P2::new(p.x + sx * ESCAPE_REACH, p.z + sz * ESCAPE_REACH);
            let r = self.resolve_at(p, to, radius, span);
            P2::new(r.x, r.z).dist2(p) >= ESCAPE_NEED * ESCAPE_NEED
        })
    }

    /// Whether some walk, however winding, takes a body from `p` to a place
    /// `ESCAPE_NEED` or more from it: from step to step of a grid of
    /// `ESCAPE_CELL` round `p`, eight ways, each a straight run that touches
    /// nothing. A corridor a body fits through with 0.25 m to spare is always
    /// found, however it lies across the grid.
    fn winds_away(&self, p: P2, radius: f32, span: Span) -> bool {
        const REACH: i32 = (ESCAPE_NEED / ESCAPE_CELL) as i32 + 1;
        const SIDE: usize = 2 * REACH as usize + 1;
        // Outward first in each direction, so an open way is found soon.
        const WAYS: [(i32, i32); 8] = [
            (1, 0),
            (0, 1),
            (-1, 0),
            (0, -1),
            (1, 1),
            (-1, 1),
            (-1, -1),
            (1, -1),
        ];
        let near = self.walk_near_span(p, radius + REACH as f32 * ESCAPE_CELL, span);
        let at = |c: (i32, i32)| {
            P2::new(
                p.x + c.0 as f32 * ESCAPE_CELL,
                p.z + c.1 as f32 * ESCAPE_CELL,
            )
        };
        let slot = |c: (i32, i32)| (c.0 + REACH) as usize * SIDE + (c.1 + REACH) as usize;
        let clear = |a: P2, b: P2| {
            near.iter()
                .all(|&i| self.keeps_off(i, a, b, radius - FREE_SLACK))
        };
        let mut seen = vec![false; SIDE * SIDE];
        seen[slot((0, 0))] = true;
        let mut stack = vec![(0, 0)];
        while let Some(c) = stack.pop() {
            for (dx, dz) in WAYS {
                let n = (c.0 + dx, c.1 + dz);
                if n.0.abs() > REACH || n.1.abs() > REACH || seen[slot(n)] {
                    continue;
                }
                if !clear(at(c), at(n)) {
                    continue;
                }
                if at(n).dist2(p) >= ESCAPE_NEED * ESCAPE_NEED {
                    return true;
                }
                seen[slot(n)] = true;
                stack.push(n);
            }
        }
        false
    }

    /// Whether a body at `p` with its feet at `y` gets away from there in strides of
    /// these lengths (the first set that does), each climbing no more than `up` and
    /// coming down any drop: `ESCAPE_NEED` from where it began, the height it gained
    /// or lost counted. On a stair the searches on the level are boxed in: a tread is
    /// all there is of a level there. A stride slides along what it meets, as a walk
    /// does, so a stair is followed however it lies; every door counts as open, as
    /// in `can_leave`. It takes what it walks out of `effort`, and with nothing
    /// left it has found no way.
    fn climbs_away(
        &self,
        terrain: &super::terrain::Terrain,
        p: P2,
        y: f32,
        up: f32,
        strides: &[&[f32]],
        effort: &Effort,
    ) -> bool {
        let left = &effort.walk;
        strides.iter().any(|lengths| {
            let key = |q: P2, feet: f32| {
                let cells = |d: f32| (d / lengths[0]).round() as i32;
                (cells(q.x - p.x), cells(q.z - p.z), cells(feet - y))
            };
            let mut seen = std::collections::HashSet::from([key(p, y)]);
            let mut from = vec![(p, y)];
            while let Some((at, feet)) = from.pop() {
                let on = Span {
                    up,
                    ..Span::on_foot(feet).past_doors()
                };
                for length in lengths.iter() {
                    for (sx, sz) in CLEAR_SPOKES.into_iter().step_by(2) {
                        // Each stride is paid for by its length (`CLIMB_WALK`).
                        let cost = (length / SUBSTEP).ceil() as u32;
                        let Some(rest) = left.get().checked_sub(cost) else {
                            return false;
                        };
                        left.set(rest);
                        #[cfg(test)]
                        SPENT.with(|s| s.set((s.get().0 + u64::from(cost), s.get().1)));
                        let to = P2::new(at.x + sx * length, at.z + sz * length);
                        let r = self.resolve_at(at, to, BODY_RADIUS, on);
                        let q = P2::new(r.x, r.z);
                        let floor = terrain.body_floor(q.x, q.z, feet, up);
                        if floor > feet + up || seen.contains(&key(q, floor)) {
                            continue;
                        }
                        let there = Span::on_foot(floor).past_doors();
                        let Some(q) = self.room_at(q, BODY_RADIUS, there) else {
                            continue;
                        };
                        let rise = floor - y;
                        if q.dist2(p) + rise * rise >= ESCAPE_NEED * ESCAPE_NEED {
                            return true;
                        }
                        if seen.insert(key(q, floor)) {
                            from.push((q, floor));
                        }
                    }
                }
            }
            false
        })
    }

    /// Whether a body may be put at `p` with its feet at `y`: with room there, and a
    /// way to leave, on the level or by a stair.
    fn stands_on(&self, terrain: &super::terrain::Terrain, p: P2, y: f32, effort: &Effort) -> bool {
        let span = Span::on_foot(y);
        self.is_free_at(p, BODY_RADIUS, span)
            && (self.can_leave_within(p, BODY_RADIUS, span, effort)
                || self.climbs_away(terrain, p, y, STEP_UP, &WALKS, effort))
    }

    /// Whether a player's body may be put at `p` with its feet at `y`: with room
    /// there and a way to leave on the level or by a stair, or with a way to leave
    /// by jumping onto and over the things about it. The long strides come first,
    /// on foot and then with a jump, and the short ones after: over the same floor
    /// the short ones walk several times as far, and most nooks that are left are
    /// left by a long stride (a deck boxed in by rails and left by a hop cost
    /// twice as much the other way round, measured 2026-12-24).
    fn player_stands_on(
        &self,
        terrain: &super::terrain::Terrain,
        p: P2,
        y: f32,
        effort: &Effort,
    ) -> bool {
        let span = Span::on_foot(y);
        let jump = super::fall::JUMP_LIFT;
        let free = self.is_free_at(p, BODY_RADIUS, span);
        (free
            && (self.can_leave_within(p, BODY_RADIUS, span, effort)
                || self.climbs_away(terrain, p, y, STEP_UP, &WALKS[..1], effort)))
            || self.climbs_away(terrain, p, y, jump, &HOPS[..1], effort)
            || (free && self.climbs_away(terrain, p, y, STEP_UP, &WALKS[1..], effort))
            || self.climbs_away(terrain, p, y, jump, &HOPS[1..], effort)
    }

    /// Whether a body may be put at `p`: free of every solid, and able to
    /// walk away.
    pub fn stands(&self, p: P2, radius: f32) -> bool {
        self.stands_at(p, radius, Span::COLUMN)
    }

    /// `stands` for a body filling `span`.
    pub fn stands_at(&self, p: P2, radius: f32, span: Span) -> bool {
        self.is_free_at(p, radius, span) && self.can_leave_at(p, radius, span)
    }

    /// The nearest place to `p` a body of `radius` can be put (`stands`): `p`
    /// itself when it will do, else where the push-out settles, else the
    /// first such point on widening rings round it. Everything that puts a
    /// body somewhere without walking it there goes through this (a login, a
    /// teleport, a port, a summon, a spawn, a landing), so nothing ever stands
    /// inside a solid or in a gap it cannot leave.
    pub fn clear_of(&self, p: P2, radius: f32) -> P2 {
        self.clear_of_at(p, radius, Span::COLUMN)
    }

    /// `clear_of` for a body filling `span`.
    pub fn clear_of_at(&self, p: P2, radius: f32, span: Span) -> P2 {
        if !p.is_finite() || self.stands_at(p, radius, span) {
            return p;
        }
        let q = self.settle(p, radius, CLEAR_PASSES, span);
        if self.stands_at(q, radius, span) {
            return q;
        }
        for ring in 1..=CLEAR_RINGS {
            let reach = ring as f32 * CLEAR_RING_STEP;
            for (sx, sz) in CLEAR_SPOKES {
                let c = P2::new(p.x + sx * reach, p.z + sz * reach);
                if self.stands_at(c, radius, span) {
                    return c;
                }
            }
        }
        p
    }

    /// Where a player's body stands that stood at `pos`, or is sent there (a login,
    /// a respawn, a port, a resurrection summon): there, when it has room and a way
    /// to leave, a jump one of them; else where any body is put (`place`). Its floor
    /// is the one its width finds (`Terrain::body_floor`: it may have stood on the
    /// rims of two things with nothing under its middle), and first the one at its
    /// feet: a step up from there may have no room for its head.
    pub fn place_player(&self, terrain: &super::terrain::Terrain, pos: Vec3f) -> Vec3f {
        self.place_player_with(terrain, pos, &Effort::for_the_spot())
    }

    /// `place_player`, with one `effort` for the spot asked for, here and in
    /// `place_with`.
    fn place_player_with(
        &self,
        terrain: &super::terrain::Terrain,
        pos: Vec3f,
        effort: &Effort,
    ) -> Vec3f {
        [DECK_EPS, STEP_UP]
            .into_iter()
            .map(|up| terrain.body_floor(pos.x, pos.z, pos.y, up))
            .find(|&y| {
                self.room_at(P2::of(pos), BODY_RADIUS, Span::on_foot(y))
                    .is_some_and(|p| self.player_stands_on(terrain, p, y, effort))
            })
            .map_or_else(
                || self.place_with(terrain, pos, effort),
                |y| Vec3f { y, ..pos },
            )
    }

    /// Where `place_player` puts a body with `walk` steps for the spot asked for
    /// in place of `CLIMB_WALK`, and how many of them it walked: the zone's proof
    /// asks what a longer search would have found.
    #[cfg(test)]
    pub(crate) fn place_player_spending(
        &self,
        terrain: &super::terrain::Terrain,
        pos: Vec3f,
        walk: u32,
    ) -> (Vec3f, u32) {
        let effort = Effort {
            walk: Cell::new(walk),
            straight: Cell::new(STRAIGHT_TRIES),
        };
        let put = self.place_player_with(terrain, pos, &effort);
        (put, walk - effort.walk.get())
    }

    /// Where a body put at `pos` stands: `pos` itself when a body can be put
    /// there, else the nearest point that is clear of every solid, that a
    /// body can walk away from, and that is ground a body stands on (a floor,
    /// not a face: moved out of a rock at a cliff's foot, a body must not be
    /// stood on the cliff), and that its feet could take it to from `pos` on
    /// the bare ground (`Terrain::walks_to`: nor on the ground above the cliff,
    /// which at the zone's edge is outside the zone). A point near by that a
    /// straight way leads to comes before one behind a wall. On its footing there:
    /// the ground, or the top of a standable solid no more than `STEP_UP` over
    /// `pos.y` (`Terrain::support`: a body saved on a bridge comes back on the
    /// bridge, one saved under it under it). A point that is already good is never
    /// moved, whatever its ground: that is the terrain's business, as it was.
    pub fn place(&self, terrain: &super::terrain::Terrain, pos: Vec3f) -> Vec3f {
        self.place_with(terrain, pos, &Effort::for_the_spot())
    }

    /// `place`, with what is left of the `effort` the spot asked for may cost;
    /// the spots near it have an allowance between them (`Effort`).
    fn place_with(&self, terrain: &super::terrain::Terrain, pos: Vec3f, effort: &Effort) -> Vec3f {
        let at = P2::of(pos);
        let near_effort = Effort::for_spots_near();
        // The floor a body put here comes to rest on: from the height asked,
        // it steps onto a top within a step of its feet, and from that one
        // onto the next (the movement step lifts a standing body so, a top a
        // tick), so the spot is judged where that ends and not on the ground
        // under a step (the walk soak's find, 2026-12-10: a body put on the
        // ground in a low step's footprint was lifted onto the step the next
        // tick, its head into a deck over it).
        let footing = |p: P2| {
            let mut y = terrain.support(p.x, p.z, pos.y, STEP_UP);
            for _ in 0..PLACE_STEPS {
                let up = terrain.support(p.x, p.z, y, STEP_UP);
                if !(up > y) {
                    break;
                }
                y = up;
            }
            y
        };
        let stands = |p: P2, effort: &Effort| self.stands_on(terrain, p, footing(p), effort);
        let floor = |p: P2| {
            terrain.deck_at(p.x, p.z, footing(p)).is_some()
                || super::fall::is_floor(terrain.gradient(p.x, p.z))
        };
        // And ground a body's feet could take it to from where it was asked,
        // on the bare ground (`Terrain::walks_to`): the nearest free floor to a
        // crag at the mountains' foot can be the top of the cliff behind it,
        // outside the zone (the measurement of 2026-12-10). Nor past the edge
        // of the plate, where the floor is lower and every step down to it.
        let good = |p: P2| {
            stands(p, &near_effort)
                && floor(p)
                && terrain.walks_to(at, p)
                && !terrain.leaves_plate(pos, p.x, p.z)
        };
        let out = if !at.is_finite() || stands(at, effort) {
            at
        } else {
            let span = Span::on_foot(footing(at));
            let settled = self.settle(at, BODY_RADIUS, CLEAR_PASSES, span);
            let near = self.walk_near_span(at, WAY_OUT_REACH + BODY_RADIUS, span);
            let rings = |reach: f32| {
                (1..=CLEAR_RINGS)
                    .map(|ring| ring as f32 * CLEAR_RING_STEP)
                    .take_while(move |r| *r <= reach)
                    .flat_map(|r| CLEAR_SPOKES.map(|(sx, sz)| (sx * r, sz * r)))
                    .map(|(dx, dz)| P2::new(at.x + dx, at.z + dz))
            };
            let straight = |c: &P2| self.straight_way(&near, at, *c, BODY_RADIUS);
            // The spots a straight way leads to that would not do: the second
            // look, at every spot, does not weigh them again.
            let mut would_not_do: Vec<usize> = Vec::new();
            Some(settled)
                .into_iter()
                .chain(rings(WAY_OUT_REACH))
                .enumerate()
                .filter(|(_, c)| straight(c))
                .find(|&(k, c)| {
                    let does = good(c);
                    if !does {
                        would_not_do.push(k);
                    }
                    does
                })
                .map(|(_, c)| c)
                .or_else(|| {
                    Some(settled)
                        .into_iter()
                        .chain(rings(f32::INFINITY))
                        .enumerate()
                        .filter(|(k, _)| would_not_do.binary_search(k).is_err())
                        .map(|(_, c)| c)
                        .find(|&c| good(c))
                })
                // No floor in reach (it never happens on the zone's ground): the
                // nearest clear point, as `clear_of` gives it.
                .unwrap_or_else(|| self.clear_of_at(at, BODY_RADIUS, span))
        };
        Vec3f {
            x: out.x,
            y: footing(out),
            z: out.z,
        }
    }

    /// Whether a body of `radius` can run straight from `a` to `b` touching
    /// no walk prism: the segment keeps the body's radius from every outline.
    /// What a mob walking along a wall asks before it turns for its goal
    /// again (`Entity::step_on`). Not finite: never clear.
    pub fn run_clear(&self, a: P2, b: P2, radius: f32) -> bool {
        self.run_clear_at(a, b, radius, Span::COLUMN)
    }

    /// `run_clear` for a body filling `span`.
    pub fn run_clear_at(&self, a: P2, b: P2, radius: f32, span: Span) -> bool {
        if !(a.is_finite() && b.is_finite()) {
            return false;
        }
        if self.walk_count == 0 {
            return true;
        }
        let reach = radius - FREE_SLACK;
        self.gather(
            &self.walk_cells,
            a.x.min(b.x) - radius,
            a.z.min(b.z) - radius,
            a.x.max(b.x) + radius,
            a.z.max(b.z) + radius,
        )
        .into_iter()
        .filter(|&i| self.meets(i, span))
        .all(|i| self.segment_gap(i, a, b) >= reach)
    }

    /// Whether the segment `a` to `b` keeps `reach` or more from prism `i`'s
    /// outline (`segment_gap`). Its bounds are asked first: most of what stands
    /// near a body is nowhere near one short step of it, and the search for a
    /// winding way out asks this of every solid near for every step it tries
    /// (1.3 ms a search in Coldrun before, measured 2026-12-24). Bounds that
    /// clear the step by a millimetre more than `reach` are enough; nearer, the
    /// outline itself is measured, so the answer is the same.
    fn keeps_off(&self, i: u32, a: P2, b: P2, reach: f32) -> bool {
        const SURE: f32 = 0.001;
        let (lo, hi) = (self.lo[i as usize], self.hi[i as usize]);
        let apart = reach + SURE;
        if a.x.min(b.x) - hi.x >= apart
            || lo.x - a.x.max(b.x) >= apart
            || a.z.min(b.z) - hi.z >= apart
            || lo.z - a.z.max(b.z) >= apart
        {
            return true;
        }
        self.segment_gap(i, a, b) >= reach
    }

    /// How near the segment `a` to `b` comes to prism `i`'s outline: 0 when
    /// it crosses it or an end is inside.
    fn segment_gap(&self, i: u32, a: P2, b: P2) -> f32 {
        let corners = self.corners(i);
        if self.holds(i, a) || self.holds(i, b) {
            return 0.0;
        }
        // Which side of the line p to q the point r is on.
        let side = |p: P2, q: P2, r: P2| (q.x - p.x) * (r.z - p.z) - (q.z - p.z) * (r.x - p.x);
        let to_segment = |r: P2, p: P2, q: P2| {
            let e = q.sub(p);
            let len2 = e.dot(e);
            let t = if len2 > 0.0 {
                (r.sub(p).dot(e) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            r.dist_to(P2::new(p.x + e.x * t, p.z + e.z * t))
        };
        let mut best = f32::INFINITY;
        let mut p = corners[corners.len() - 1];
        for &q in corners {
            let crosses =
                side(a, b, p) * side(a, b, q) < 0.0 && side(p, q, a) * side(p, q, b) < 0.0;
            if crosses {
                return 0.0;
            }
            best = best
                .min(to_segment(a, p, q))
                .min(to_segment(b, p, q))
                .min(to_segment(p, a, b))
                .min(to_segment(q, a, b));
            p = q;
        }
        best
    }

    /// Whether a sight prism stands between `a` and `b` (world points already
    /// at eye height): the line passes through an outline between its base
    /// and its top. A point that is not finite sees nothing.
    pub fn sight_blocked(&self, a: Vec3f, b: Vec3f) -> bool {
        let finite = |p: Vec3f| p.x.is_finite() && p.y.is_finite() && p.z.is_finite();
        if !(finite(a) && finite(b)) {
            return true;
        }
        if self.sight_all.is_empty() {
            return false;
        }
        let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
        let (z0, z1) = (a.z.min(b.z), a.z.max(b.z));
        let cells = (i64::from(cell(x1)) - i64::from(cell(x0)) + 1)
            * (i64::from(cell(z1)) - i64::from(cell(z0)) + 1);
        if cells > SIGHT_CELL_LIMIT {
            return self
                .sight_all
                .iter()
                .any(|&i| !self.is_open_leaf(i) && self.line_meets(i, a, b));
        }
        self.gather(&self.sight_cells, x0, z0, x1, z1)
            .into_iter()
            .any(|i| !self.is_open_leaf(i) && self.line_meets(i, a, b))
    }

    fn line_meets(&self, i: u32, a: Vec3f, b: Vec3f) -> bool {
        let corners = self.sight_corners(i);
        let (mut t0, mut t1) = (0.0f32, 1.0f32);
        let from = P2::of(a);
        let along = P2::new(b.x - a.x, b.z - a.z);
        let mut p = corners[corners.len() - 1];
        for &q in corners {
            let e = q.sub(p);
            let normal = P2::new(e.z, -e.x);
            let behind = from.sub(p).dot(normal);
            let rate = along.dot(normal);
            if rate.abs() < 0.000_000_000_001 {
                if behind > 0.0 {
                    return false;
                }
            } else {
                let t = -behind / rate;
                if rate < 0.0 {
                    t0 = t0.max(t);
                } else {
                    t1 = t1.min(t);
                }
                if t0 > t1 {
                    return false;
                }
            }
            p = q;
        }
        let i = i as usize;
        let (base, top) = (self.base[i], self.top[i]);
        // A line that begins or ends inside this prism is not blocked by it:
        // a body under a tree on a slope has its eye inside the crown, and
        // sees out as it is seen. (No body is ever inside a prism that stands
        // in its way; this is crowns, roofs and lintels.) Every other prism
        // on the line still blocks.
        if (t0 == 0.0 && a.y > base && a.y < top) || (t1 == 1.0 && b.y > base && b.y < top) {
            return false;
        }
        let y0 = a.y + (b.y - a.y) * t0;
        let y1 = a.y + (b.y - a.y) * t1;
        y0.max(y1) > base && y0.min(y1) < top
    }
}

/// The obstacles this binary was built with. Parsed once; a file that does
/// not parse or whose hash does not match stops the server at first use,
/// which the world's start makes the boot line.
pub fn compiled() -> &'static std::sync::Arc<Obstacles> {
    static OBSTACLES: OnceLock<std::sync::Arc<Obstacles>> = OnceLock::new();
    OBSTACLES.get_or_init(|| {
        std::sync::Arc::new(
            Obstacles::parse(OBSTACLES_BIN).unwrap_or_else(|e| {
                panic!("obstacles.bin must be valid; fix the embedded file: {e}")
            }),
        )
    })
}

/// The compiled obstacles with every door standing open: what the proofs of
/// where a body can get to read, since anyone may open any door.
#[cfg(test)]
pub fn compiled_doors_open() -> std::sync::Arc<Obstacles> {
    let open = (**compiled()).clone();
    for id in 0..open.door_count() as u16 {
        open.set_open(id, true);
    }
    std::sync::Arc::new(open)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};

    fn p(x: f32, z: f32) -> P2 {
        P2::new(x, z)
    }

    /// A 10 m square house at the origin's east and a tree to its north.
    fn yard() -> Obstacles {
        Obstacles::from_prisms(&[
            Prism::rect(5.0, -5.0, 15.0, 5.0, 0.0, 4.0),
            Prism::round(0.0, 12.0, 0.3, 6, 0.0, 8.0),
        ])
        .unwrap()
    }

    fn dist_to_rect(q: P2, x0: f32, z0: f32, x1: f32, z1: f32) -> f32 {
        let dx = (x0 - q.x).max(0.0).max(q.x - x1);
        let dz = (z0 - q.z).max(0.0).max(q.z - z1);
        (dx * dx + dz * dz).sqrt()
    }

    /// A standable piece: a box `rect` with the stand flag.
    fn deck(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Prism {
        let mut d = Prism::rect(x0, z0, x1, z1, base, top);
        d.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        d
    }

    /// A step 0.4 m high, a block 1.2 m high, a bridge with its underside
    /// 2.5 m up, and a rock 0.4 m high that is no floor.
    fn stand_yard() -> Obstacles {
        Obstacles::from_prisms(&[
            deck(0.0, 0.0, 2.0, 2.0, -1.0, 0.4),
            deck(10.0, 0.0, 12.0, 2.0, -1.0, 1.2),
            deck(20.0, -5.0, 24.0, 5.0, 2.5, 2.8),
            Prism::rect(30.0, 0.0, 32.0, 2.0, -1.0, 0.4),
        ])
        .unwrap()
    }

    #[test]
    fn a_step_is_stepped_onto_and_a_block_or_a_rock_is_a_wall() {
        let o = stand_yard();
        let foot = Span::on_foot(0.0);
        // Onto the 0.4 m step from the ground: no wall.
        assert!(o.is_free_at(p(1.0, 1.0), BODY_RADIUS, foot));
        // The 1.2 m block is more than a step: a wall from the ground...
        assert!(!o.is_free_at(p(11.0, 1.0), BODY_RADIUS, foot));
        // ...and no wall to a body whose feet are on its top or above it.
        assert!(o.is_free_at(p(11.0, 1.0), BODY_RADIUS, Span::on_foot(1.2)));
        assert!(o.is_free_at(p(11.0, 1.0), BODY_RADIUS, Span::in_air(1.25)));
        // In the air a step is a wall until the feet are over it.
        assert!(!o.is_free_at(p(1.0, 1.0), BODY_RADIUS, Span::in_air(0.2)));
        // A rock that is no floor is a column, however high the feet.
        assert!(!o.is_free_at(p(31.0, 1.0), BODY_RADIUS, foot));
        assert!(!o.is_free_at(p(31.0, 1.0), BODY_RADIUS, Span::in_air(5.0)));
        // The old question (every prism a column) is unchanged.
        assert!(!o.is_free(p(1.0, 1.0), BODY_RADIUS));
    }

    #[test]
    fn a_body_walks_under_a_bridge_whose_underside_clears_its_head() {
        let o = stand_yard();
        // Feet at 0: the head at 2.0, the underside at 2.5.
        assert!(o.is_free_at(p(22.0, 0.0), BODY_RADIUS, Span::on_foot(0.0)));
        // Feet at 0.6: the head at 2.6 meets the bridge.
        assert!(!o.is_free_at(p(22.0, 0.0), BODY_RADIUS, Span::on_foot(0.6)));
        // A step under it is a step, not a wall.
        let r = o.resolve_at(p(18.0, 0.0), p(22.0, 0.0), BODY_RADIUS, Span::on_foot(0.0));
        assert!(
            !r.deflected && (r.x - 22.0).abs() < 1e-4 && r.z == 0.0,
            "{r:?}"
        );
    }

    #[test]
    fn the_top_under_a_point_and_the_ceiling_over_a_body() {
        let o = stand_yard();
        assert_eq!(o.stand_top(p(1.0, 1.0), 0.5), Some(0.4));
        // A top higher than the feet may reach is not the floor.
        assert_eq!(o.stand_top(p(11.0, 1.0), 0.5), None);
        assert_eq!(o.stand_top(p(11.0, 1.0), 1.2), Some(1.2));
        // The rock is no floor.
        assert_eq!(o.stand_top(p(31.0, 1.0), 10.0), None);
        // The bridge hangs over a body under it, and over one whose edge
        // alone is under it.
        assert_eq!(o.ceiling(p(22.0, 0.0), BODY_RADIUS, 2.0), Some(2.5));
        assert_eq!(o.ceiling(p(19.8, 0.0), BODY_RADIUS, 2.0), Some(2.5));
        assert_eq!(o.ceiling(p(19.0, 0.0), BODY_RADIUS, 2.0), None);
        // Nothing hangs over a body on top of the bridge.
        assert_eq!(o.ceiling(p(22.0, 0.0), BODY_RADIUS, 4.8), None);
        // An underside exactly at the head counts.
        assert_eq!(o.ceiling(p(22.0, 0.0), BODY_RADIUS, 2.5), Some(2.5));
        for bad in [f32::NAN, f32::INFINITY] {
            assert_eq!(o.stand_top(p(bad, 1.0), 1.0), None);
            assert_eq!(o.ceiling(p(22.0, 0.0), BODY_RADIUS, bad), None);
        }
    }

    /// A yard closed by a wall along z = 0 with a doorway 1.1 m wide in it, a
    /// door in the doorway and stone over it.
    fn door_yard() -> Obstacles {
        Obstacles::from_prisms(&[
            Prism::rect(-6.0, 0.0, -0.55, 0.3, 0.0, 3.0),
            Prism::rect(0.55, 0.0, 6.0, 0.3, 0.0, 3.0),
            deck(-0.55, 0.0, 0.55, 0.3, 2.3, 3.0),
            Prism::door(-0.55, 0.0, 0.55, 0.3, 0.0, 2.3),
        ])
        .unwrap()
    }

    #[test]
    fn a_shut_door_is_a_wall_and_an_open_one_is_not_there() {
        let o = door_yard();
        let foot = Span::on_foot(0.0);
        let at = |x: f32, y: f32, z: f32| Vec3f { x, y, z };
        let through = |o: &Obstacles| {
            let mut at = p(0.0, -2.0);
            for _ in 0..20 {
                let r = o.resolve_at(at, p(at.x, at.z + 0.25), BODY_RADIUS, foot);
                at = p(r.x, r.z);
            }
            at
        };
        // Shut: a body rests against it, no line of sight passes it, and its
        // top is a floor like any solid's.
        assert!(
            (through(&o).z + BODY_RADIUS).abs() < 1e-3,
            "held at its face"
        );
        assert!(o.sight_blocked(at(0.0, 1.2, -2.0), at(0.0, 1.2, 2.0)));
        assert!(!o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, foot));
        assert_eq!(
            o.shut_door_between(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, foot),
            Some(0)
        );
        assert_eq!(o.stand_top(p(0.0, 0.15), 2.5), Some(2.3));
        assert_eq!(o.door_moves(), 0, "no door has moved yet");

        assert!(o.set_open(0, true));
        // Its move is counted, once: told to stand as it stands, it has not
        // moved, and neither has a door there is none of.
        assert!(!o.set_open(0, true) && !o.set_open(7, true));
        assert_eq!(o.door_moves(), 1);
        assert!(through(&o).z > 2.0, "open, it is walked through");
        assert!(!o.sight_blocked(at(0.0, 1.2, -2.0), at(0.0, 1.2, 2.0)));
        assert!(o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, foot));
        assert_eq!(
            o.shut_door_between(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, foot),
            None
        );
        assert_eq!(o.stand_top(p(0.0, 0.15), 2.29), None, "nothing to stand on");
        // The stone over it is where it was: a wall to a body at its height,
        // a ceiling to one that jumps in the doorway.
        assert!(!o.is_free_at(p(0.0, 0.15), BODY_RADIUS, Span::in_air(0.6)));
        assert_eq!(o.ceiling(p(0.0, 0.15), BODY_RADIUS, 2.0), Some(2.3));

        assert!(o.set_open(0, false));
        assert_eq!((o.door_moves(), o.clone().door_moves()), (2, 2));
        assert!((through(&o).z + BODY_RADIUS).abs() < 1e-3, "shut again");
    }

    #[test]
    fn asking_past_the_doors_opens_none_of_them() {
        let o = door_yard();
        let foot = Span::on_foot(0.0);
        assert!(o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, foot.past_doors()));
        assert!(!o.run_clear_at(p(3.0, -2.0), p(3.0, 2.0), BODY_RADIUS, foot.past_doors()));
        assert!(!o.is_open(0));
        // But one that is left shut: wall to that question too, and no other is.
        let but = |id: u16| foot.past_doors_but(ShutDoors::NONE.with(id));
        assert!(!o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, but(0)));
        assert!(o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, but(7)));
        assert!(!o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, foot));
        // Wall to a span, it is wall standing open too, asked past the doors or not.
        assert!(o.set_open(0, true));
        assert!(o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, foot));
        assert!(!o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, but(0)));
        let walled = foot.walled_by(ShutDoors::NONE.with(0));
        assert!(!o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, walled));
        assert!(o.run_clear_at(p(0.0, -2.0), p(0.0, 2.0), BODY_RADIUS, but(7)));
    }

    /// The doors left shut are a short list: the newest stay when it is full.
    #[test]
    fn the_doors_left_shut_are_the_newest_few() {
        let mut shut = ShutDoors::NONE;
        assert!(shut.is_empty() && !shut.holds(0));
        for id in 0..12u16 {
            shut = shut.with(id);
            assert!(shut.holds(id) && !shut.is_empty());
        }
        assert_eq!(shut, shut.with(11), "one already in it changes nothing");
        assert!((4..12).all(|id| shut.holds(id)), "the last eight");
        assert!(!(0..4).any(|id| shut.holds(id)), "the first four are gone");
        assert!(
            !ShutDoors::NONE.with(3).holds(0),
            "an empty place is no door"
        );
    }

    #[test]
    fn a_door_is_known_by_its_place_among_the_doors() {
        let o = Obstacles::from_prisms(&[
            Prism::rect(20.0, 0.0, 21.0, 1.0, 0.0, 3.0),
            Prism::door(0.0, 0.0, 1.2, 0.3, 4.0, 6.3),
            Prism::rect(30.0, 0.0, 31.0, 1.0, 0.0, 3.0),
            Prism::door(10.0, 0.0, 10.3, 2.0, 0.0, 2.3),
        ])
        .unwrap();
        assert_eq!(o.door_count(), 2);
        let first = o.door(0).unwrap();
        assert_eq!(first.middle.into_tuple(), (0.6, 4.0, 0.15));
        assert_eq!(first.top, 6.3);
        assert!(first.through.x.abs() < 1e-6 && first.through.z.abs() == 1.0);
        let second = o.door(1).unwrap();
        assert!(second.through.z.abs() < 1e-6 && second.through.x.abs() == 1.0);
        assert!(o.door(2).is_none());
        // Opening tells whether it changed anything, and an id no door has
        // changes nothing.
        assert!(o.set_open(1, true) && !o.set_open(1, true));
        assert!(!o.set_open(2, true) && !o.is_open(2));
        assert_eq!(o.open_doors(), vec![1]);
        // The copy a world makes for itself has doors of its own.
        let copy = o.clone();
        assert!(copy.is_open(1));
        copy.set_open(0, true);
        copy.set_open(1, false);
        assert_eq!((o.open_doors(), copy.open_doors()), (vec![1], vec![0]));
    }

    /// Where a leaf would touch a body: in the doorway, at its height, or on
    /// the way through it.
    #[test]
    fn a_leaf_meets_a_body_in_its_doorway() {
        let o = door_yard();
        o.set_open(0, true);
        let meets = |a: P2, b: P2, feet: f32| o.leaf_meets(0, a, b, feet, BODY_RADIUS);
        let inside = p(0.0, 0.15);
        assert!(meets(inside, inside, 0.0));
        let beside = p(0.0, -0.39);
        assert!(meets(beside, beside, 0.0), "its shoulder is in the way");
        let clear = p(0.0, -0.41);
        assert!(!meets(clear, clear, 0.0));
        assert!(meets(clear, p(0.0, 0.5), 0.0), "walking in");
        assert!(!meets(clear, p(0.0, -1.5), 0.0), "walking off");
        // On the floor above, and in a cellar under it.
        assert!(!meets(inside, inside, 2.6));
        assert!(!meets(inside, inside, -2.1));
        assert!(!o.leaf_meets(1, inside, inside, 0.0, BODY_RADIUS));
    }

    #[test]
    fn a_door_that_is_not_a_whole_solid_is_refused_and_a_whole_one_is_read_back() {
        for flags in [
            FLAG_DOOR,
            FLAG_DOOR | FLAG_WALK,
            FLAG_DOOR | FLAG_WALK | FLAG_SIGHT,
            16,
        ] {
            let mut odd = Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, 1.0);
            odd.flags = flags;
            assert!(Obstacles::from_prisms(&[odd.clone()]).is_err(), "{flags}");
            assert!(Obstacles::parse(&Obstacles::encode(&[odd])).is_err());
        }
        let prisms = [
            Prism::rect(5.0, 0.0, 6.0, 1.0, 0.0, 3.0),
            Prism::door(0.0, 0.0, 1.2, 0.3, 0.0, 2.3),
        ];
        let read = Obstacles::parse(&Obstacles::encode(&prisms)).unwrap();
        assert_eq!(read.door_count(), 1);
        assert_eq!(read.prism(1).unwrap(), prisms[1]);
        assert!(!read.is_open(0), "every door is shut to begin with");
    }

    /// A house of two rooms one behind the other, each 2.6 m by 2.4 m inside:
    /// a door in its front, and a doorway against the east wall between them.
    fn small_house(door: bool) -> Obstacles {
        let mut prisms = vec![
            Prism::rect(-1.6, 0.0, -1.3, 5.6, 0.0, 3.0),
            Prism::rect(1.3, 0.0, 1.6, 5.6, 0.0, 3.0),
            Prism::rect(-1.6, 5.3, 1.6, 5.6, 0.0, 3.0),
            Prism::rect(-1.6, 0.0, -0.55, 0.3, 0.0, 3.0),
            Prism::rect(0.55, 0.0, 1.6, 0.3, 0.0, 3.0),
            Prism::rect(-1.3, 2.7, 0.2, 2.9, 0.0, 3.0),
        ];
        if door {
            prisms.push(Prism::door(-0.55, 0.0, 0.55, 0.3, 0.0, 2.3));
        } else {
            // Walled up, front and middle.
            prisms.push(Prism::rect(-0.55, 0.0, 0.55, 0.3, 0.0, 3.0));
            prisms.push(Prism::rect(0.2, 2.7, 1.3, 2.9, 0.0, 3.0));
        }
        Obstacles::from_prisms(&prisms).unwrap()
    }

    /// A body put in a room stays in it: the room's shut door counts as a way
    /// out, and so does a way out that no straight walk finds. Walled up, the
    /// same room holds nobody.
    #[test]
    fn a_body_put_in_a_shut_room_stays_there() {
        let ground = super::super::terrain::Terrain::flat(20, 20.0, 0.0);
        let house = small_house(true);
        let walled = small_house(false);
        let mut wound = 0;
        for (x, z) in [
            (0.0, 1.5),
            (-0.8, 0.75),
            (-0.85, 3.4),
            (-0.4, 4.1),
            (-0.8, 4.8),
        ] {
            let asked = Vec3f { x, y: 0.0, z };
            assert_eq!(
                house.place(&ground, asked).into_tuple(),
                asked.into_tuple(),
                "moved out of its room"
            );
            let straight = CLEAR_SPOKES.iter().any(|(sx, sz)| {
                let to = p(x + sx * ESCAPE_REACH, z + sz * ESCAPE_REACH);
                let foot = Span::on_foot(0.0).past_doors();
                let r = house.resolve_at(p(x, z), to, BODY_RADIUS, foot);
                p(r.x, r.z).dist_to(p(x, z)) >= ESCAPE_NEED
            });
            wound += usize::from(!straight);
            let put = walled.place(&ground, asked);
            assert!(
                put.x.abs() > 1.6 || !(0.0..=5.6).contains(&put.z),
                "left in a walled-up room at {put:?}"
            );
        }
        assert!(wound >= 1, "no spot here needed the winding search");
    }

    /// A gap too narrow for a body by a few centimetres is no way out, however
    /// the winding search's grid lies across it.
    #[test]
    fn the_winding_way_out_never_slips_through_a_gap_too_narrow() {
        for (gap, out) in [(0.78f32, false), (0.72, false), (1.1, true)] {
            for turn in 0..12 {
                // The house's front wall is two round posts `gap` apart, the
                // whole house turned a little further each time.
                let (sin, cos) = (turn as f32 * 0.131).sin_cos();
                let at = |x: f32, z: f32| p(x * cos - z * sin, x * sin + z * cos);
                let slab = |x0: f32, z0: f32, x1: f32, z1: f32| Prism {
                    corners: vec![at(x0, z0), at(x1, z0), at(x1, z1), at(x0, z1)],
                    ..Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, 3.0)
                };
                let o = Obstacles::from_prisms(&[
                    slab(-1.6, 0.0, -1.3, 3.6),
                    slab(1.3, 0.0, 1.6, 3.6),
                    slab(-1.6, 3.3, 1.6, 3.6),
                    slab(-1.6, 0.0, -gap * 0.5, 0.02),
                    slab(gap * 0.5, 0.0, 1.6, 0.02),
                ])
                .unwrap();
                assert_eq!(
                    o.can_leave(at(-0.75, 2.75), BODY_RADIUS),
                    out,
                    "a gap of {gap} m, turned {turn}"
                );
            }
        }
    }

    /// A solid's bounds only ever spare the measuring of its outline: whether a
    /// step keeps a body's width off a solid comes out the same with them and
    /// without, for steps beside solids, across them and far from them.
    #[test]
    fn a_solids_bounds_never_change_whether_a_step_keeps_off_it() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(20261224);
        let mut prisms = Vec::new();
        for _ in 0..40 {
            let (x, z) = (rng.gen_range(-10.0..10.0), rng.gen_range(-10.0..10.0f32));
            if rng.gen_bool(0.5) {
                let sides = rng.gen_range(3..9);
                prisms.push(Prism::round(x, z, rng.gen_range(0.1..1.5), sides, 0.0, 3.0));
            } else {
                let (w, d) = (rng.gen_range(0.05..4.0), rng.gen_range(0.05..4.0f32));
                prisms.push(Prism::rect(x, z, x + w, z + d, 0.0, 3.0));
            }
        }
        let o = Obstacles::from_prisms(&prisms).unwrap();
        let (mut near, mut far) = (0, 0);
        for _ in 0..20_000 {
            let a = p(rng.gen_range(-12.0..12.0), rng.gen_range(-12.0..12.0));
            let b = p(
                a.x + rng.gen_range(-0.5..0.5f32),
                a.z + rng.gen_range(-0.5..0.5f32),
            );
            let reach = rng.gen_range(0.2..0.6f32);
            for i in 0..prisms.len() as u32 {
                let keeps = o.segment_gap(i, a, b) >= reach;
                assert_eq!(
                    o.keeps_off(i, a, b, reach),
                    keeps,
                    "{a:?} to {b:?}, solid {i}, a reach of {reach}"
                );
                if keeps {
                    far += 1;
                } else {
                    near += 1;
                }
            }
        }
        assert!(near > 1_000 && far > 1_000, "{near} near, {far} far");
    }

    /// A body whose edge is in a wall is pushed off it on its own side, by no
    /// more than its radius, however little room there is there; only one with
    /// its middle in something is put elsewhere.
    #[test]
    fn a_graze_is_pushed_off_on_the_side_it_is_on() {
        let o = small_house(true);
        let foot = Span::on_foot(0.0);
        // 5 cm into the west wall from inside the room.
        let from = p(-1.3 + BODY_RADIUS - 0.05, 2.0);
        let r = o.resolve_at(from, p(from.x - 0.1, from.z), BODY_RADIUS, foot);
        assert!(r.deflected);
        assert!((r.x - (-1.3 + BODY_RADIUS)).abs() < 1e-3 && (r.z - 2.0).abs() < 1e-4);
        // The same from outside, at the same wall.
        let from = p(-1.6 - BODY_RADIUS + 0.05, 2.0);
        let r = o.resolve_at(from, p(from.x + 0.1, from.z), BODY_RADIUS, foot);
        assert!((r.x - (-1.6 - BODY_RADIUS)).abs() < 1e-3);
        let mut rng = rand::rngs::StdRng::seed_from_u64(20261222);
        let mut grazes = 0;
        while grazes < 2000 {
            let at = p(rng.gen_range(-2.2..2.2), rng.gen_range(-0.6..6.2));
            if o.is_free_at(at, BODY_RADIUS, foot) {
                continue;
            }
            let Some(off) = o.off_a_graze(at, BODY_RADIUS, foot) else {
                continue;
            };
            grazes += 1;
            assert!(o.is_free_at(off, BODY_RADIUS, foot));
            let within = |q: P2| q.x.abs() < 1.45 && (0.15..5.45).contains(&q.z);
            assert_eq!(
                within(at),
                within(off),
                "{at:?} was put through a wall to {off:?}"
            );
        }
    }

    #[test]
    fn a_stand_flag_without_the_walk_flag_is_refused() {
        let mut odd = Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, 1.0);
        odd.flags = FLAG_SIGHT | FLAG_STAND;
        assert!(Obstacles::from_prisms(&[odd.clone()]).is_err());
        let bytes = Obstacles::encode(&[odd]);
        assert!(Obstacles::parse(&bytes).is_err());
    }

    #[test]
    fn nothing_near_a_step_leaves_it_untouched() {
        let o = yard();
        let r = o.resolve(p(-50.0, -50.0), p(-49.7, -50.1), BODY_RADIUS);
        assert_eq!((r.x, r.z, r.deflected), (-49.7, -50.1, false));
        let empty = Obstacles::empty();
        let r = empty.resolve(p(6.0, 0.0), p(6.3, 0.0), BODY_RADIUS);
        assert_eq!((r.x, r.z, r.deflected), (6.3, 0.0, false));
    }

    #[test]
    fn a_step_into_a_wall_stops_at_it() {
        let o = yard();
        // Straight at the west face from 1 m out, in 0.25 m steps.
        let mut at = p(4.0, 0.0);
        for _ in 0..20 {
            let r = o.resolve(at, p(at.x + 0.25, at.z), BODY_RADIUS);
            at = p(r.x, r.z);
        }
        assert!((at.x - (5.0 - BODY_RADIUS)).abs() < 1e-3, "rests at {at:?}");
        assert!(at.z.abs() < 1e-4);
        assert!(o.is_free(at, BODY_RADIUS));
    }

    #[test]
    fn a_step_at_an_angle_slides_along_the_wall() {
        let o = yard();
        // Pressed against the west face, heading north-east: the part into
        // the wall is lost, the part along it is kept whole.
        let from = p(5.0 - BODY_RADIUS, 0.0);
        let r = o.resolve(from, p(from.x + 0.2, from.z + 0.2), BODY_RADIUS);
        assert!(r.deflected);
        assert!((r.x - from.x).abs() < 1e-4, "held at the face, got {}", r.x);
        assert!(
            (r.z - 0.2).abs() < 1e-4,
            "kept its way along it, got {}",
            r.z
        );
    }

    /// A long step nearly along a wall, drifting into it by a few millimetres
    /// over its length: no one piece is turned by `DEFLECT_EPS`, yet the
    /// target lies inside the solid. The step must say it was turned, so a
    /// caller does not take the target (the walk fuzz's find, 2026-12-09).
    #[test]
    fn a_long_step_drifting_into_a_wall_says_it_was_turned() {
        let o =
            Obstacles::from_prisms(&[Prism::rect(-36.0, -37.5, -35.0, -32.5, 0.0, 3.0)]).unwrap();
        let from = p(-34.6, -36.000336);
        let to = p(-34.60239, -33.142426);
        assert!(o.is_free(from, BODY_RADIUS));
        assert!(
            !o.is_free(to, BODY_RADIUS),
            "the case needs a target inside"
        );
        let r = o.resolve(from, to, BODY_RADIUS);
        assert!(r.deflected, "a step whose target is not free was turned");
        assert!(o.is_free(p(r.x, r.z), BODY_RADIUS));
    }

    #[test]
    fn a_body_slides_round_a_trunk() {
        let o = yard();
        // Walk north a little west of the trunk's middle (past the end of
        // its flat south face): it is turned aside and comes out past the
        // trunk, never inside its grown outline.
        let mut at = p(-0.2, 10.0);
        let mut deflected = false;
        for _ in 0..40 {
            let r = o.resolve(at, p(at.x, at.z + 0.25), BODY_RADIUS);
            deflected |= r.deflected;
            at = p(r.x, r.z);
            assert!(o.is_free(at, BODY_RADIUS), "inside the trunk at {at:?}");
        }
        assert!(deflected);
        assert!(at.z > 13.0, "got past the trunk, stopped at {at:?}");
        assert!(at.x < -0.3, "went round its west side, at {at:?}");
    }

    #[test]
    fn a_body_run_square_into_a_flat_face_stops() {
        // The same trunk met dead on its flat south face: nothing along the
        // face to keep, so the body rests against it until it steers. The
        // boundary is the solid's own shape, flat faces included.
        let o = yard();
        let mut at = p(-0.05, 10.0);
        for _ in 0..40 {
            let r = o.resolve(at, p(at.x, at.z + 0.25), BODY_RADIUS);
            at = p(r.x, r.z);
        }
        let face = 12.0 - 0.3 * (std::f32::consts::PI / 3.0).sin();
        assert!(
            (at.z - (face - BODY_RADIUS)).abs() < 2e-3,
            "rests at {at:?}"
        );
        assert!((at.x + 0.05).abs() < 1e-4);
    }

    #[test]
    fn the_largest_step_crosses_nothing() {
        // A fence rail 7 cm thick, and a step far longer than a tick allows:
        // the body ends on the side it started.
        let o = Obstacles::from_prisms(&[Prism::rect(-20.0, 0.0, 20.0, 0.07, 0.4, 0.5)]).unwrap();
        for step in [0.25f32, 0.4125, 1.0, 3.0, 12.5] {
            let r = o.resolve(p(0.3, -1.0), p(0.3, -1.0 + step), BODY_RADIUS);
            assert!(r.z < 0.0, "a {step} m step ended at z {}", r.z);
            assert!(o.is_free(p(r.x, r.z), BODY_RADIUS));
        }
    }

    #[test]
    fn a_body_squeezed_between_solids_is_never_squirted_across_one() {
        // A thin wall with a pillar hard against it on the near side: however
        // a body is driven into the notch between them, it never ends on the
        // wall's far side.
        let o = Obstacles::from_prisms(&[
            Prism::rect(-10.0, 0.0, 10.0, 0.05, 0.0, 3.0),
            Prism::round(0.0, -0.45, 0.4, 5, 0.0, 3.0),
            Prism::round(1.1, -0.3, 0.25, 4, 0.0, 3.0),
        ])
        .unwrap();
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        for _ in 0..400 {
            let mut at = p(rng.gen_range(-3.0..4.0), rng.gen_range(-3.0..-1.4));
            let aim = p(rng.gen_range(-0.6..1.6), rng.gen_range(0.2..2.0));
            for _ in 0..60 {
                let d = aim.sub(at);
                let len = d.dot(d).sqrt().max(1e-6);
                let step: f32 = rng.gen_range(0.05..0.4125);
                let r = o.resolve(
                    at,
                    p(at.x + d.x / len * step, at.z + d.z / len * step),
                    BODY_RADIUS,
                );
                at = p(r.x, r.z);
                assert!(at.z < 0.0, "crossed the wall, at {at:?}");
                assert!(o.is_free(at, BODY_RADIUS));
            }
        }
    }

    #[test]
    fn a_corner_between_two_walls_holds() {
        // Two walls meeting in an inside corner: a body run into the corner
        // settles there, free, and never passes either wall.
        let o = Obstacles::from_prisms(&[
            Prism::rect(0.0, 0.0, 10.0, 1.0, 0.0, 3.0),
            Prism::rect(-1.0, -10.0, 0.0, 1.0, 0.0, 3.0),
        ])
        .unwrap();
        let mut at = p(3.0, -3.0);
        for _ in 0..60 {
            let r = o.resolve(at, p(at.x - 0.2, at.z + 0.2), BODY_RADIUS);
            at = p(r.x, r.z);
            assert!(o.is_free(at, BODY_RADIUS), "not free at {at:?}");
        }
        assert!((at.x - BODY_RADIUS).abs() < 2e-3 && (at.z + BODY_RADIUS).abs() < 2e-3);
    }

    #[test]
    fn a_body_inside_a_solid_is_put_out_at_the_nearest_edge() {
        let o = yard();
        // 1 m inside the house's west face: out through that face, not the far one.
        let out = o.clear_of(p(6.0, 0.0), BODY_RADIUS);
        assert!((out.x - (5.0 - BODY_RADIUS)).abs() < 1e-3 && out.z.abs() < 1e-4);
        // A step from inside is spent getting out, whatever it aimed at.
        let r = o.resolve(p(6.0, 0.0), p(9.0, 0.0), BODY_RADIUS);
        assert!(r.deflected);
        assert!((r.x - (5.0 - BODY_RADIUS)).abs() < 1e-3);
        // A free point is its own answer.
        assert_eq!(o.clear_of(p(-3.0, -3.0), BODY_RADIUS), p(-3.0, -3.0));
    }

    /// A body wedged between two blocks at the foot of a wall. The nearest free
    /// ground is past the wall; it is let out the way it could have come in, and
    /// not at all by a step where that is too far for one (2026-12-23).
    #[test]
    fn a_wedged_body_is_never_let_out_through_a_wall() {
        let o = Obstacles::from_prisms(&[
            Prism::rect(-2.0, -2.0, -0.25, 0.4, 0.0, 2.0),
            Prism::rect(0.25, -2.0, 2.0, 0.4, 0.0, 2.0),
            Prism::rect(-5.0, 0.4, 5.0, 0.5, 0.0, 3.0),
        ])
        .unwrap();
        let deep = p(0.0, -0.2);
        assert!(o.clear_of(deep, BODY_RADIUS).z > 0.5, "the search's answer");
        let stays = o.resolve(deep, p(0.1, -0.2), BODY_RADIUS);
        assert_eq!((stays.x, stays.z, stays.deflected), (0.0, -0.2, true));
        let t = crate::world::terrain::Terrain::flat(4, 10.0, 0.0)
            .with_obstacles(std::sync::Arc::new(o.clone()));
        let at = |z: f32| Vec3f { x: 0.0, y: 0.0, z };
        let out = o.way_out(&t, at(-0.2));
        assert!(out.z < -2.3 && out.x.abs() < 0.8, "{out:?}");
        // Nearer the open end a step does it.
        let near = o.resolve(p(0.0, -1.6), p(0.1, -1.6), BODY_RADIUS);
        assert!(
            near.z < -2.3 && o.is_free(p(near.x, near.z), BODY_RADIUS),
            "{near:?}"
        );
    }

    #[test]
    fn a_body_wedged_between_solids_is_found_a_free_place() {
        // A cross of two long thin walls: the push-out from its middle
        // ping-pongs, and the ring search finds open ground.
        let o = Obstacles::from_prisms(&[
            Prism::rect(-6.0, -0.1, 6.0, 0.1, 0.0, 2.0),
            Prism::rect(-0.1, -6.0, 0.1, 6.0, 0.0, 2.0),
        ])
        .unwrap();
        let out = o.clear_of(p(0.0, 0.0), BODY_RADIUS);
        assert!(o.is_free(out, BODY_RADIUS), "still inside at {out:?}");
        assert!(out.dist2(p(0.0, 0.0)).sqrt() < 2.0);
    }

    #[test]
    fn a_body_is_never_put_in_a_gap_it_cannot_leave() {
        // Four pillars round a gap just wide enough to stand in: free, and
        // closed all round. A body put there, or pushed out of a pillar
        // towards it, is stood outside the ring instead.
        let ring = [
            Prism::rect(-1.5, -1.5, -0.45, 1.5, 0.0, 3.0),
            Prism::rect(0.45, -1.5, 1.5, 1.5, 0.0, 3.0),
            Prism::rect(-1.5, -1.5, 1.5, -0.45, 0.0, 3.0),
            Prism::rect(-1.5, 0.45, 1.5, 1.5, 0.0, 3.0),
        ];
        let o = Obstacles::from_prisms(&ring).unwrap();
        let middle = p(0.0, 0.0);
        assert!(o.is_free(middle, BODY_RADIUS), "the gap holds a body");
        assert!(!o.can_leave(middle, BODY_RADIUS), "and lets none out");
        let put = o.clear_of(middle, BODY_RADIUS);
        assert!(o.stands(put, BODY_RADIUS), "put at {put:?}");
        assert!(put.x.abs() > 1.5 || put.z.abs() > 1.5, "outside the ring");
        // Open ground and a spot beside a single wall are left alone.
        assert!(o.can_leave(p(20.0, 20.0), BODY_RADIUS));
        let beside = p(1.5 + BODY_RADIUS, 0.0);
        assert_eq!(o.clear_of(beside, BODY_RADIUS), beside);
    }

    #[test]
    fn nothing_non_finite_moves_or_sees() {
        let o = yard();
        let r = o.resolve(p(1.0, 1.0), p(f32::NAN, 1.0), BODY_RADIUS);
        assert_eq!((r.x, r.z, r.deflected), (1.0, 1.0, false));
        let r = o.resolve(p(f32::INFINITY, 1.0), p(1.0, 1.0), BODY_RADIUS);
        assert!(r.x.is_infinite() && !r.deflected);
        assert!(!o.is_free(p(f32::NAN, 0.0), BODY_RADIUS));
        let at = |x: f32, y: f32, z: f32| Vec3f { x, y, z };
        assert!(o.sight_blocked(at(f32::NAN, 1.0, 0.0), at(1.0, 1.0, 0.0)));
    }

    #[test]
    fn random_walks_never_end_inside_anything() {
        // A wood of trunks and walls, bodies driven through it at every
        // heading with steps up to the fastest a player takes: every position
        // is free, and no step moves a body further than it asked to go.
        let mut rng = rand::rngs::StdRng::seed_from_u64(20261117);
        let mut prisms = Vec::new();
        for _ in 0..120 {
            let (x, z) = (rng.gen_range(-40.0..40.0), rng.gen_range(-40.0..40.0f32));
            if rng.gen_bool(0.7) {
                prisms.push(Prism::round(x, z, rng.gen_range(0.2..1.5), 6, 0.0, 6.0));
            } else {
                let (w, d) = (rng.gen_range(0.1..6.0), rng.gen_range(0.1..6.0f32));
                prisms.push(Prism::rect(x, z, x + w, z + d, 0.0, 4.0));
            }
        }
        let o = Obstacles::from_prisms(&prisms).unwrap();
        for _ in 0..200 {
            let start = p(rng.gen_range(-45.0..45.0), rng.gen_range(-45.0..45.0));
            let mut at = o.clear_of(start, BODY_RADIUS);
            assert!(o.is_free(at, BODY_RADIUS));
            let heading: f32 = rng.gen_range(0.0..std::f32::consts::TAU);
            for _ in 0..80 {
                let step: f32 = rng.gen_range(0.05..0.4125);
                let to = p(at.x + heading.cos() * step, at.z + heading.sin() * step);
                let r = o.resolve(at, to, BODY_RADIUS);
                let got = p(r.x, r.z);
                assert!(o.is_free(got, BODY_RADIUS), "{at:?} to {to:?} ended inside");
                // Never further than the step's pieces allow between them.
                let pieces = (step / SUBSTEP).floor() + 1.0;
                assert!(
                    got.dist2(at).sqrt() <= step * PIECE_STRETCH + pieces * 2.0 * FREE_SLACK + 1e-4,
                    "{at:?} to {to:?} moved {} for a {step} step",
                    got.dist2(at).sqrt()
                );
                at = got;
            }
        }
    }

    #[test]
    fn the_same_step_gives_the_same_answer() {
        let o = yard();
        let a = o.resolve(p(4.3, -4.9), p(4.7, -4.6), BODY_RADIUS);
        let b = o.resolve(p(4.3, -4.9), p(4.7, -4.6), BODY_RADIUS);
        assert_eq!(a, b);
    }

    #[test]
    fn a_line_through_a_solid_is_blocked_and_one_over_it_is_not() {
        let o = yard();
        let at = |x: f32, y: f32, z: f32| Vec3f { x, y, z };
        // Through the house at eye height.
        assert!(o.sight_blocked(at(0.0, 1.2, 0.0), at(20.0, 1.2, 0.0)));
        // The same line from either end.
        assert!(o.sight_blocked(at(20.0, 1.2, 0.0), at(0.0, 1.2, 0.0)));
        // Past its corner.
        assert!(!o.sight_blocked(at(0.0, 1.2, 6.0), at(20.0, 1.2, 6.0)));
        // Over its roof (the house is 4 m tall).
        assert!(!o.sight_blocked(at(0.0, 5.0, 0.0), at(20.0, 5.0, 0.0)));
        // Down from above onto ground beyond it: the line is over the roof
        // where it crosses the outline.
        assert!(!o.sight_blocked(at(0.0, 30.0, 0.0), at(25.0, 1.2, 0.0)));
        // Down from above into the yard behind it, steeply enough to hit the wall.
        assert!(o.sight_blocked(at(0.0, 6.0, 0.0), at(16.0, 1.2, 0.0)));
        // Stopping short of it.
        assert!(!o.sight_blocked(at(0.0, 1.2, 0.0), at(4.0, 1.2, 0.0)));
        // A point looking at itself beside it.
        assert!(!o.sight_blocked(at(4.0, 1.2, 0.0), at(4.0, 1.2, 0.0)));
    }

    /// A body on a slope beside a tree can have its eye inside the tree's
    /// crown (a sight-only prism). It sees out, and is seen; the crown still
    /// blocks a line that passes clean through it, and a wall beyond still
    /// blocks. Before, such a body could see nothing and nothing could see it.
    #[test]
    fn a_line_from_inside_a_crown_sees_out_and_other_solids_still_block() {
        let crown = Prism {
            flags: FLAG_SIGHT,
            sight_scale: 1.0,
            ..Prism::round(0.0, 0.0, 2.0, 8, 1.4, 9.0)
        };
        let o =
            Obstacles::from_prisms(&[crown, Prism::rect(10.0, -5.0, 11.0, 5.0, 0.0, 6.0)]).unwrap();
        let at = |x: f32, y: f32, z: f32| Vec3f { x, y, z };
        let inside = at(0.5, 2.0, 0.0);
        // Out of the crown to open ground, both ways round.
        assert!(!o.sight_blocked(inside, at(-8.0, 1.2, 0.0)));
        assert!(!o.sight_blocked(at(-8.0, 1.2, 0.0), inside));
        // The wall beyond is not its own crown: still blocked.
        assert!(o.sight_blocked(inside, at(15.0, 1.2, 0.0)));
        // Clean through the crown from outside to outside: blocked.
        assert!(o.sight_blocked(at(-8.0, 3.0, 0.0), at(8.0, 3.0, 0.0)));
        // Under the crown's base the point is not inside it at all.
        assert!(!o.sight_blocked(at(0.5, 1.2, 0.0), at(-8.0, 1.2, 0.0)));
    }

    /// The straight run a mob asks about before it leaves a wall: clear when
    /// the whole segment keeps a body's radius from every solid.
    #[test]
    fn a_run_is_clear_only_with_a_bodys_width_to_spare() {
        let o = yard();
        // Along the house's west face, a body's radius off it: clear.
        assert!(o.run_clear(
            p(5.0 - BODY_RADIUS, -4.0),
            p(5.0 - BODY_RADIUS, 4.0),
            BODY_RADIUS
        ));
        // Nearer than that, or into it, or across its corner: not.
        assert!(!o.run_clear(p(4.8, -4.0), p(4.8, 4.0), BODY_RADIUS));
        assert!(!o.run_clear(p(2.0, 0.0), p(8.0, 0.0), BODY_RADIUS));
        assert!(!o.run_clear(p(4.0, 6.0), p(6.0, 4.9), BODY_RADIUS));
        // Past the corner with room: clear.
        assert!(o.run_clear(p(4.0, 6.0), p(8.0, 5.5), BODY_RADIUS));
        // Clean through the house, both ends outside: not.
        assert!(!o.run_clear(p(0.0, 0.0), p(20.0, 0.0), BODY_RADIUS));
        assert!(!o.run_clear(p(f32::NAN, 0.0), p(1.0, 0.0), BODY_RADIUS));
        assert!(Obstacles::empty().run_clear(p(0.0, 0.0), p(20.0, 0.0), BODY_RADIUS));
    }

    /// A body moved out of a solid is stood on a floor: with a cliff face on
    /// the near side of a rock and level ground on the far side, it goes to
    /// the level ground, though the face is nearer.
    #[test]
    fn a_body_moved_out_of_a_solid_is_stood_on_a_floor() {
        // West of x = 0 the ground climbs at 70 degrees; east of it, flat.
        let mut heights = vec![0.0f32; 21 * 21];
        for iz in 0..21 {
            for ix in 0..10 {
                heights[iz * 21 + ix] = (10 - ix) as f32 * 10.0 * 70f32.to_radians().tan();
            }
        }
        let ground =
            super::super::terrain::Terrain::from_heights(20, 10.0, [0.0; 3], 0.0, heights).unwrap();
        // A rock whose west edge is at the cliff's foot; the point is nearer
        // its west edge.
        let o = Obstacles::from_prisms(&[Prism::rect(0.2, -2.0, 4.2, 2.0, 0.0, 3.0)]).unwrap();
        let put = o.place(
            &ground,
            Vec3f {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
        );
        assert!(o.is_free(p(put.x, put.z), BODY_RADIUS));
        assert!(
            super::super::fall::is_floor(ground.gradient(put.x, put.z)),
            "stood on a face at {put:?}"
        );
        assert!(put.x > 0.0, "on the level side: {put:?}");
    }

    #[test]
    fn a_crown_blocks_above_its_base_and_not_under_it() {
        // A crown from 2 m to 9 m, 3 m across, drawn in by half for sight.
        let crown = Prism {
            flags: FLAG_SIGHT,
            sight_scale: 0.5,
            ..Prism::round(0.0, 0.0, 3.0, 8, 2.0, 9.0)
        };
        let o = Obstacles::from_prisms(&[crown]).unwrap();
        let at = |x: f32, y: f32, z: f32| Vec3f { x, y, z };
        // Under it at eye height: seen.
        assert!(!o.sight_blocked(at(-10.0, 1.2, 0.0), at(10.0, 1.2, 0.0)));
        // Through its middle at 5 m: blocked.
        assert!(o.sight_blocked(at(-10.0, 5.0, 0.0), at(10.0, 5.0, 0.0)));
        // 2 m off its axis at 5 m: outside the drawn-in outline, seen.
        assert!(!o.sight_blocked(at(-10.0, 5.0, 2.0), at(10.0, 5.0, 2.0)));
        // It stands in nobody's way.
        assert!(o.is_free(p(0.0, 0.0), BODY_RADIUS));
        let r = o.resolve(p(-1.0, 0.0), p(-0.7, 0.0), BODY_RADIUS);
        assert!(!r.deflected);
    }

    #[test]
    fn a_file_round_trips_and_a_damaged_one_is_refused() {
        let prisms = vec![
            Prism::rect(5.0, -5.0, 15.0, 5.0, 0.0, 4.0),
            Prism {
                flags: FLAG_SIGHT,
                sight_scale: 0.5,
                ..Prism::round(0.0, 12.0, 2.5, 6, 1.6, 9.7)
            },
        ];
        let bytes = Obstacles::encode(&prisms);
        let o = Obstacles::parse(&bytes).unwrap();
        assert_eq!(o.len(), 2);
        assert_eq!(o.walk_count(), 1);
        assert_eq!(o.hash_hex().len(), 12);
        assert_eq!(
            o.prism(0).unwrap().corners,
            prisms[0].corners,
            "the corners come back as written"
        );

        // One float changed: the hash no longer matches.
        let mut edited = bytes.clone();
        edited[HEADER_BYTES + 4] ^= 0x01;
        let err = Obstacles::parse(&edited).unwrap_err();
        assert!(err.contains("hash"), "{err}");
        // Cut short.
        assert!(Obstacles::parse(&bytes[..bytes.len() - 8]).is_err());
        assert!(Obstacles::parse(&bytes[..20]).is_err());
        // The wrong magic.
        let mut other = bytes.clone();
        other[0] ^= 0xFF;
        assert!(Obstacles::parse(&other).is_err());
    }

    #[test]
    fn an_outline_that_is_not_convex_and_counter_clockwise_is_refused() {
        // Clockwise.
        let mut clockwise = Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, 1.0);
        clockwise.corners.reverse();
        assert!(Obstacles::from_prisms(&[clockwise]).is_err());
        // A dart: one corner pushed in.
        let dart = Prism {
            corners: vec![p(0.0, 0.0), p(4.0, 0.0), p(1.0, 1.0), p(0.0, 4.0)],
            ..Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, 1.0)
        };
        assert!(Obstacles::from_prisms(&[dart]).is_err());
        // Two corners, no flags, a top under its base, a NaN.
        let mut two = Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, 1.0);
        two.corners.truncate(2);
        assert!(Obstacles::from_prisms(&[two]).is_err());
        let mut none = Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, 1.0);
        none.flags = 0;
        assert!(Obstacles::from_prisms(&[none]).is_err());
        assert!(Obstacles::from_prisms(&[Prism::rect(0.0, 0.0, 1.0, 1.0, 2.0, 1.0)]).is_err());
        assert!(Obstacles::from_prisms(&[Prism::rect(0.0, 0.0, f32::NAN, 1.0, 0.0, 1.0)]).is_err());
    }

    /// The fixtures' own scenery: boxes, columns of a few shapes (their
    /// corners written out, so no cosine's last bit can differ between
    /// builds), some drawn in for sight, some sight-only crowns.
    fn fixture_prisms(rng: &mut rand::rngs::StdRng) -> Vec<Prism> {
        const HEX: [(f32, f32); 6] = [
            (1.0, 0.0),
            (0.5, 0.866),
            (-0.5, 0.866),
            (-1.0, 0.0),
            (-0.5, -0.866),
            (0.5, -0.866),
        ];
        const PENT: [(f32, f32); 5] = [
            (1.0, 0.0),
            (0.309, 0.951),
            (-0.809, 0.588),
            (-0.809, -0.588),
            (0.309, -0.951),
        ];
        let mut prisms = Vec::new();
        for i in 0..48 {
            let (x, z): (f32, f32) = (rng.gen_range(-30.0..30.0), rng.gen_range(-30.0..30.0));
            let snap = |v: f32| (v * 1000.0).round() / 1000.0;
            let (x, z) = (snap(x), snap(z));
            let top = snap(rng.gen_range(0.5..9.0));
            let mut prism = match i % 3 {
                0 => Prism::rect(
                    x,
                    z,
                    snap(x + rng.gen_range(0.07..7.0)),
                    snap(z + rng.gen_range(0.07..7.0)),
                    0.0,
                    top,
                ),
                1 => {
                    let r: f32 = rng.gen_range(0.2..1.6);
                    Prism {
                        corners: HEX
                            .iter()
                            .map(|(cx, cz)| P2::new(snap(x + cx * r), snap(z + cz * r)))
                            .collect(),
                        ..Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, top)
                    }
                }
                _ => {
                    let r: f32 = rng.gen_range(0.1..2.6);
                    Prism {
                        corners: PENT
                            .iter()
                            .map(|(cx, cz)| P2::new(snap(x + cx * r), snap(z + cz * r)))
                            .collect(),
                        ..Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, top)
                    }
                }
            };
            match i % 5 {
                3 => {
                    // A crown: sight only, off the ground, drawn in.
                    prism.flags = FLAG_SIGHT;
                    prism.base = 1.5;
                    prism.top = prism.base + top;
                    prism.sight_scale = 0.5;
                }
                4 => prism.sight_scale = 0.8,
                // A floor: a step, a block or a deck to stand on, and every
                // other one a slab whose underside is off the ground, to
                // walk under.
                1 => {
                    prism.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                    if i % 2 == 0 {
                        prism.base = snap(rng.gen_range(1.8..3.5));
                        prism.top = prism.base + 0.3;
                    } else {
                        prism.top = snap(rng.gen_range(0.2..2.0));
                    }
                }
                // A door, and every other one stands open (`fixture_doors`).
                2 if i % 2 == 0 => {
                    prism.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND | FLAG_DOOR;
                    prism.top = snap(prism.top.min(2.6));
                }
                _ => {}
            }
            prisms.push(prism);
        }
        // North of all that, a house of two small rooms, one behind the
        // other, with a shut door in the front and a doorway between, and
        // beside it a closet with no way out at all.
        for (x0, z0, x1, z1) in [
            (-2.0, 44.0, -1.7, 51.0),
            (1.7, 44.0, 2.0, 51.0),
            (-2.0, 50.7, 2.0, 51.0),
            (-2.0, 44.0, -0.55, 44.3),
            (0.55, 44.0, 2.0, 44.3),
            (-1.7, 47.4, 0.5, 47.6),
            (8.0, 44.0, 8.2, 46.6),
            (10.4, 44.0, 10.6, 46.6),
            (8.0, 44.0, 10.6, 44.2),
            (8.0, 46.4, 10.6, 46.6),
        ] {
            prisms.push(Prism::rect(x0, z0, x1, z1, 0.0, 3.0));
        }
        prisms.push(Prism::door(-0.55, 44.0, 0.55, 44.3, 0.0, 2.3));
        // North of the house, what a body comes down between: blocks with
        // gaps it does not fit in, before a wall, and a flight of stairs
        // between two walls.
        let block = |x0: f32, z0: f32, x1: f32, z1: f32, top: f32| Prism {
            flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
            ..Prism::rect(x0, z0, x1, z1, 0.0, top)
        };
        for (x0, z0, x1, z1, top) in [
            (-6.0, 60.0, -4.5, 62.0, 0.6),
            (-4.2, 60.0, -2.9, 61.4, 0.9),
            (-4.2, 61.9, -2.9, 64.0, 1.1),
            (-2.4, 60.0, -1.0, 63.0, 0.45),
            (-6.0, 62.6, -4.6, 64.0, 0.8),
            (-0.3, 60.0, 0.6, 63.0, 1.2),
        ] {
            prisms.push(block(x0, z0, x1, z1, top));
        }
        prisms.push(Prism::rect(-6.5, 64.5, 1.5, 64.8, 0.0, 3.0));
        for k in 0..9 {
            let (x, top) = (4.0 + 0.205 * k as f32, 0.166 * (k + 1) as f32);
            prisms.push(block(snap3(x), 61.0, snap3(x + 0.205), 61.9, snap3(top)));
        }
        prisms.push(Prism::rect(3.5, 60.7, 6.6, 61.0, 0.0, 4.5));
        prisms.push(Prism::rect(3.5, 61.9, 6.6, 62.2, 0.0, 4.5));
        // East of those, two slots a body does not fit in. One side of the
        // first stands a hair more than a step over the ground: no wall to a
        // body on its way down (`Span::over_floor`'s slack), one to a body on
        // its feet there. One side of the second stands a step exactly, and is
        // in nobody's way.
        for (x0, x1, top) in [
            (20.0, 22.0, 0.5003),
            (22.6, 24.6, 0.65),
            (26.0, 28.0, STEP_UP),
            (28.6, 30.6, 0.65),
        ] {
            prisms.push(block(x0, 60.0, x1, 63.0, top));
        }
        // East again, what the landing rule is about (`Terrain::landing_floor`):
        // a stair with a wall hard by the corner where a body comes down past
        // its side. Headed for the ground from beside the upper treads, the
        // body is pushed off the corner of the one just over its feet into the
        // wall and back, and has no room; headed for a lower tread it steps
        // over that one, so the lower tread is its floor; and standing there
        // the treads straight ahead of it push it clear, and it comes down.
        for k in 0..9 {
            let (x, top) = (41.74 + 0.205 * k as f32, 0.166 * (k + 1) as f32);
            prisms.push(block(snap3(x), 62.1, snap3(x + 0.205), 63.0, snap3(top)));
        }
        prisms.push(Prism::rect(40.598, 60.2, 42.598, 62.05, 0.0, 3.0));
        prisms
    }

    /// Somewhere among the fixtures' blocks or on their stair, a body in the
    /// air with its feet at a height over the floor there.
    fn between_blocks(rng: &mut rand::rngs::StdRng, o: &Obstacles) -> (P2, Span) {
        let at = if rng.gen_bool(0.7) {
            p(rng.gen_range(-7.0..1.5), rng.gen_range(59.0..65.5))
        } else {
            p(rng.gen_range(3.4..6.4), rng.gen_range(61.2..61.7))
        };
        let feet = snap3(rng.gen_range(0.0..1.6));
        let floor = o.stand_top(at, feet).unwrap_or(0.0);
        let up = snap3(Span::over_floor(feet, floor).up);
        (
            at,
            Span {
                up,
                ..Span::in_air(feet)
            },
        )
    }

    /// Every other door of the fixtures' scenery stands open.
    fn open_fixture_doors(o: &Obstacles) {
        for id in (0..o.door_count() as u16).step_by(2) {
            o.set_open(id, true);
        }
    }

    /// The rule's answers on a fixed set of cases, as text the client's
    /// `tools/check_obstacle_rule.gd` replays through its GDScript copy of
    /// the rule. Only cases whose answer does not hang on the last bit are
    /// kept: each is asked again with its inputs nudged, and dropped unless
    /// the answers agree.
    fn rule_fixtures() -> String {
        use std::fmt::Write;
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x0B57_AC1E);
        let prisms = fixture_prisms(&mut rng);
        let o = Obstacles::from_prisms(&prisms).unwrap();
        assert!(o.door_count() >= 5, "{} doors", o.door_count());
        open_fixture_doors(&o);
        let mut out = String::new();
        out.push_str(
            "# Written by `cargo test` (world/obstacles.rs, rule_fixtures); do not edit.\n\
             # Regenerate with PD_WRITE_FIXTURES=1 after a deliberate change to the rule.\n\
             # prism flags base top sight_scale n x z ...\n\
             # door id open: how each door stands for every case below\n\
             # step from_x from_z to_x to_z radius -> x z deflected\n\
             # clear x z radius -> x z\n\
             # sight ax ay az bx by bz -> blocked\n\
             # stepat from_x from_z to_x to_z radius feet up -> x z deflected\n\
             # top x z max_y -> top (none: no floor)\n\
             # ceiling x z radius above -> underside (none: nothing over)\n\
             # leave x z radius feet up -> whether a body put there can walk away\n\
             # room x z radius feet up -> where a body there has room (none: nowhere)\n\
             # rim x z radius over highest -> the tops under its rim, highest first (none)\n\
             # floor x z feet up -> the floor of a body there, on flat ground at 0\n\
             # landing x z feet up -> the floor a body in the air there lands on\n",
        );
        for q in &prisms {
            write!(
                out,
                "prism {} {:?} {:?} {:?} {}",
                q.flags,
                q.base,
                q.top,
                q.sight_scale,
                q.corners.len()
            )
            .unwrap();
            for c in &q.corners {
                write!(out, " {:?} {:?}", c.x, c.z).unwrap();
            }
            out.push('\n');
        }
        for id in 0..o.door_count() as u16 {
            writeln!(out, "door {id} {}", u8::from(o.is_open(id))).unwrap();
        }
        const NUDGE: f32 = 0.000_05;
        const SAME: f32 = 0.001;
        let nudges = [(NUDGE, 0.0), (-NUDGE, 0.0), (0.0, NUDGE), (0.0, -NUDGE)];
        let close = |a: P2, b: P2| a.dist2(b).sqrt() <= SAME;

        let mut steps = 0;
        while steps < 600 {
            let start = p(rng.gen_range(-34.0..34.0), rng.gen_range(-34.0..34.0));
            // Mostly from free ground; one in ten from wherever it fell.
            let from = if rng.gen_bool(0.9) {
                o.clear_of(start, BODY_RADIUS)
            } else {
                start
            };
            let (dx, dz): (f32, f32) = (rng.gen_range(-1.0..1.0), rng.gen_range(-1.0..1.0));
            let len = (dx * dx + dz * dz).sqrt();
            if len < 0.05 {
                continue;
            }
            let step: f32 = rng.gen_range(0.02..0.45);
            let pieces = step / SUBSTEP;
            if (pieces - pieces.round()).abs() < 0.01 {
                continue;
            }
            let to = p(from.x + dx / len * step, from.z + dz / len * step);
            let r = o.resolve(from, to, BODY_RADIUS);
            let steady = nudges.iter().all(|(nx, nz)| {
                let n = o.resolve(
                    p(from.x + nx, from.z + nz),
                    p(to.x + nx, to.z + nz),
                    BODY_RADIUS,
                );
                n.deflected == r.deflected && close(p(n.x, n.z), p(r.x, r.z))
            });
            // Half the kept cases are ones something turned aside.
            if !steady || (!r.deflected && steps % 2 == 0) {
                continue;
            }
            writeln!(
                out,
                "step {:?} {:?} {:?} {:?} {:?} -> {:?} {:?} {}",
                from.x,
                from.z,
                to.x,
                to.z,
                BODY_RADIUS,
                r.x,
                r.z,
                u8::from(r.deflected)
            )
            .unwrap();
            steps += 1;
        }

        let mut clears = 0;
        while clears < 150 {
            let at = p(rng.gen_range(-32.0..32.0), rng.gen_range(-32.0..32.0));
            let c = o.clear_of(at, BODY_RADIUS);
            let steady = nudges
                .iter()
                .all(|(nx, nz)| close(o.clear_of(p(at.x + nx, at.z + nz), BODY_RADIUS), c));
            // Mostly points that had to be moved.
            if !steady || (c == at && clears % 4 != 0) {
                continue;
            }
            writeln!(
                out,
                "clear {:?} {:?} {:?} -> {:?} {:?}",
                at.x, at.z, BODY_RADIUS, c.x, c.z
            )
            .unwrap();
            clears += 1;
        }

        let mut sights = 0;
        while sights < 400 {
            let a = Vec3f {
                x: rng.gen_range(-34.0..34.0),
                y: rng.gen_range(0.2..10.0),
                z: rng.gen_range(-34.0..34.0),
            };
            let b = Vec3f {
                x: a.x + rng.gen_range(-30.0..30.0),
                y: rng.gen_range(0.2..10.0),
                z: a.z + rng.gen_range(-30.0..30.0),
            };
            let blocked = o.sight_blocked(a, b);
            let shifts = [
                (0.002f32, 0.0f32, 0.0f32),
                (-0.002, 0.0, 0.0),
                (0.0, 0.002, 0.0),
                (0.0, -0.002, 0.0),
                (0.0, 0.0, 0.002),
                (0.0, 0.0, -0.002),
            ];
            let steady = shifts.iter().all(|(sx, sy, sz)| {
                let moved = Vec3f {
                    x: a.x + sx,
                    y: a.y + sy,
                    z: a.z + sz,
                };
                o.sight_blocked(moved, b) == blocked
            });
            if !steady || (!blocked && sights % 2 == 0) {
                continue;
            }
            writeln!(
                out,
                "sight {:?} {:?} {:?} {:?} {:?} {:?} -> {}",
                a.x,
                a.y,
                a.z,
                b.x,
                b.y,
                b.z,
                u8::from(blocked)
            )
            .unwrap();
            sights += 1;
        }

        // Steps with a body's span (docs/design/standing_on_scenery.md): on
        // foot from the ground or a top, in the air at any height.
        let mut spanned = 0;
        while spanned < 400 {
            let start = p(rng.gen_range(-34.0..34.0), rng.gen_range(-34.0..34.0));
            let feet = match rng.gen_range(0..4) {
                0 => 0.0,
                1 => o.stand_top(start, 10.0).unwrap_or(0.0),
                _ => snap3(rng.gen_range(0.0..5.0)),
            };
            let up = if rng.gen_bool(0.5) { STEP_UP } else { 0.0 };
            let span = Span {
                feet,
                up,
                past_doors: false,
                but: ShutDoors::NONE,
            };
            let from = if rng.gen_bool(0.9) {
                o.clear_of_at(start, BODY_RADIUS, span)
            } else {
                start
            };
            let (dx, dz): (f32, f32) = (rng.gen_range(-1.0..1.0), rng.gen_range(-1.0..1.0));
            let len = (dx * dx + dz * dz).sqrt();
            if len < 0.05 {
                continue;
            }
            let step: f32 = rng.gen_range(0.02..0.45);
            let pieces = step / SUBSTEP;
            if (pieces - pieces.round()).abs() < 0.01 {
                continue;
            }
            let to = p(from.x + dx / len * step, from.z + dz / len * step);
            let r = o.resolve_at(from, to, BODY_RADIUS, span);
            let same = |n: Resolved| n.deflected == r.deflected && close(p(n.x, n.z), p(r.x, r.z));
            let steady = nudges.iter().all(|(nx, nz)| {
                same(o.resolve_at(
                    p(from.x + nx, from.z + nz),
                    p(to.x + nx, to.z + nz),
                    BODY_RADIUS,
                    span,
                ))
            }) && [-0.01f32, 0.01].iter().all(|df| {
                same(o.resolve_at(
                    from,
                    to,
                    BODY_RADIUS,
                    Span {
                        feet: feet + df,
                        ..span
                    },
                ))
            });
            if !steady || (!r.deflected && spanned % 2 == 0) {
                continue;
            }
            writeln!(
                out,
                "stepat {:?} {:?} {:?} {:?} {:?} {:?} {:?} -> {:?} {:?} {}",
                from.x,
                from.z,
                to.x,
                to.z,
                BODY_RADIUS,
                feet,
                up,
                r.x,
                r.z,
                u8::from(r.deflected)
            )
            .unwrap();
            spanned += 1;
        }

        // Among blocks and on a stair (`between_blocks`): the step of a body
        // wedged there, whether one has room, and the tops under its rim.
        let lower = |s: Span, by: f32| Span {
            feet: s.feet + by,
            ..s
        };
        let near = |a: Option<P2>, b: Option<P2>| match (a, b) {
            (Some(a), Some(b)) => close(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let point = |v: Option<P2>| v.map_or("none".into(), |v| format!("{:?} {:?}", v.x, v.z));
        let mut wedged = 0;
        while wedged < 150 {
            let (at, span) = between_blocks(&mut rng, &o);
            let ask = |at: P2, span: Span| o.resolve_at(at, p(at.x + 0.2, at.z), BODY_RADIUS, span);
            let r = ask(at, span);
            let same = |n: Resolved| n.deflected == r.deflected && close(p(n.x, n.z), p(r.x, r.z));
            let steady = nudges
                .iter()
                .all(|(nx, nz)| same(ask(p(at.x + nx, at.z + nz), span)))
                && [-0.01f32, 0.01]
                    .iter()
                    .all(|&by| same(ask(at, lower(span, by))));
            // Nor one let out to a place it only just has room in: whether the
            // pushes come to it hangs on the last bit.
            let snug = BODY_RADIUS + 0.95 * FREE_SLACK;
            let just = p(r.x, r.z) != at && !o.is_free_at(p(r.x, r.z), snug, span);
            if !steady || just || o.is_free_at(at, BODY_RADIUS, span) {
                continue;
            }
            writeln!(
                out,
                "stepat {:?} {:?} {:?} {:?} {:?} {:?} {:?} -> {:?} {:?} {}",
                at.x,
                at.z,
                at.x + 0.2,
                at.z,
                BODY_RADIUS,
                span.feet,
                span.up,
                r.x,
                r.z,
                u8::from(r.deflected)
            )
            .unwrap();
            wedged += 1;
        }
        let mut rooms = 0;
        while rooms < 150 {
            let (at, span) = between_blocks(&mut rng, &o);
            let r = o.room_at(at, BODY_RADIUS, span);
            let steady = nudges
                .iter()
                .all(|(nx, nz)| near(o.room_at(p(at.x + nx, at.z + nz), BODY_RADIUS, span), r))
                && [-0.01f32, 0.01]
                    .iter()
                    .all(|&by| near(o.room_at(at, BODY_RADIUS, lower(span, by)), r));
            if !steady || (r == Some(at) && rooms % 4 != 0) {
                continue;
            }
            writeln!(
                out,
                "room {:?} {:?} {:?} {:?} {:?} -> {}",
                at.x,
                at.z,
                BODY_RADIUS,
                span.feet,
                span.up,
                point(r)
            )
            .unwrap();
            rooms += 1;
        }
        let mut rims = 0;
        while rims < 150 {
            let (at, span) = between_blocks(&mut rng, &o);
            let over = snap3(span.feet - rng.gen_range(0.0..1.0));
            let highest = snap3(span.feet + rng.gen_range(0.0..0.8));
            let ask =
                |at: P2, by: f32| o.rim_tops(at, BODY_RADIUS, over + 0.0005 + by, highest + by);
            let tops = ask(at, 0.0);
            let steady = nudges
                .iter()
                .all(|(nx, nz)| ask(p(at.x + nx, at.z + nz), 0.0) == tops)
                && [-0.01f32, 0.01].iter().all(|&by| ask(at, by) == tops);
            if !steady || (tops.is_empty() && rims % 4 != 0) {
                continue;
            }
            let listed: Vec<String> = tops.iter().map(|t| format!("{t:?}")).collect();
            let listed = if tops.is_empty() {
                "none".to_string()
            } else {
                listed.join(" ")
            };
            writeln!(
                out,
                "rim {:?} {:?} {:?} {:?} {:?} -> {listed}",
                at.x,
                at.z,
                BODY_RADIUS,
                over + 0.0005,
                highest
            )
            .unwrap();
            rims += 1;
        }

        // The floor of a player's body, its width counted, on flat ground: half of
        // them held up by a top their rim is over and not their middle.
        let flat = crate::world::terrain::Terrain::flat(100, 10.0, 0.0)
            .with_obstacles(std::sync::Arc::new(o.clone()));
        // The floor there, where a nudge does not change it.
        let steady_floor = |at: P2, feet: f32, up: f32| {
            let ask = |at: P2, by: f32| flat.body_floor(at.x, at.z, feet + by, up);
            let on = ask(at, 0.0);
            let steady = nudges
                .iter()
                .all(|(nx, nz)| ask(p(at.x + nx, at.z + nz), 0.0) == on)
                && [-0.01f32, 0.01].iter().all(|&by| ask(at, by) == on);
            steady.then_some(on)
        };
        let (mut floors, mut held) = (0, 0);
        while floors < 200 {
            let (at, _) = between_blocks(&mut rng, &o);
            let feet = snap3(rng.gen_range(0.0..1.6));
            let up = if rng.gen_bool(0.5) { STEP_UP } else { 0.0 };
            let Some(on) = steady_floor(at, feet, up) else {
                continue;
            };
            let by_its_rim = on > flat.support(at.x, at.z, feet, up);
            if !by_its_rim && floors >= 2 * held.max(1) {
                continue;
            }
            writeln!(
                out,
                "floor {:?} {:?} {:?} {:?} -> {:?}",
                at.x, at.z, feet, up, on
            )
            .unwrap();
            floors += 1;
            held += usize::from(by_its_rim);
        }
        // And in the two slots east of the blocks, asked by hand, since no dice
        // find half a millimetre: beside the top a hair over a step a body is
        // held up by it, on foot or coming down, unless the other side is open;
        // beside the top a step high it comes down.
        for (x, z, feet, up, want) in [
            (22.3, 61.5, 0.05, STEP_UP, 0.5003),
            (22.3, 61.5, 0.3, STEP_UP, 0.5003),
            (22.3, 61.5, 0.6, 0.0, 0.5003),
            (22.25, 61.0, 0.05, STEP_UP, 0.5003),
            (19.7, 61.5, 0.05, STEP_UP, 0.0),
            (28.3, 61.5, 0.05, STEP_UP, 0.0),
            (28.3, 61.5, 0.6, 0.0, 0.0),
        ] {
            let on = steady_floor(p(x, z), feet, up);
            assert_eq!(on, Some(want), "the floor at ({x}, {z}) from {feet}");
            writeln!(out, "floor {x:?} {z:?} {feet:?} {up:?} -> {want:?}").unwrap();
        }

        let show = |v: Option<f32>| v.map_or("none".to_string(), |v| format!("{v:?}"));
        let mut tops = 0;
        while tops < 150 {
            let at = p(rng.gen_range(-32.0..32.0), rng.gen_range(-32.0..32.0));
            let max_y = snap3(rng.gen_range(0.0..6.0));
            let t = o.stand_top(at, max_y);
            let steady = nudges
                .iter()
                .all(|(nx, nz)| o.stand_top(p(at.x + nx, at.z + nz), max_y) == t)
                && [-0.01f32, 0.01]
                    .iter()
                    .all(|d| o.stand_top(at, max_y + d) == t);
            // Mostly points over a floor.
            if !steady || (t.is_none() && tops % 4 != 0) {
                continue;
            }
            writeln!(out, "top {:?} {:?} {:?} -> {}", at.x, at.z, max_y, show(t)).unwrap();
            tops += 1;
        }

        let mut ceilings = 0;
        while ceilings < 150 {
            let at = p(rng.gen_range(-32.0..32.0), rng.gen_range(-32.0..32.0));
            let above = snap3(rng.gen_range(0.0..4.0));
            let c = o.ceiling(at, BODY_RADIUS, above);
            let steady = nudges
                .iter()
                .all(|(nx, nz)| o.ceiling(p(at.x + nx, at.z + nz), BODY_RADIUS, above) == c)
                && [-0.01f32, 0.01]
                    .iter()
                    .all(|d| o.ceiling(at, BODY_RADIUS, above + d) == c);
            // Mostly points with something over them.
            if !steady || (c.is_none() && ceilings % 4 != 0) {
                continue;
            }
            writeln!(
                out,
                "ceiling {:?} {:?} {:?} {:?} -> {}",
                at.x,
                at.z,
                BODY_RADIUS,
                above,
                show(c)
            )
            .unwrap();
            ceilings += 1;
        }

        // Whether a body put somewhere can walk away: mostly in the little
        // house, whose front door is shut (a door counts as open here).
        let mut leaves = 0;
        while leaves < 150 {
            let at = match leaves % 3 {
                0 => p(rng.gen_range(-32.0..32.0), rng.gen_range(-32.0..32.0)),
                1 => p(rng.gen_range(-1.3..1.3), rng.gen_range(44.6..50.4)),
                _ => p(rng.gen_range(8.6..10.0), rng.gen_range(44.6..46.0)),
            };
            let span = Span::on_foot(0.0);
            if !o.is_free_at(at, BODY_RADIUS, span) {
                continue;
            }
            let leave = o.can_leave_at(at, BODY_RADIUS, span);
            let steady = nudges.iter().all(|(nx, nz)| {
                o.can_leave_at(p(at.x + nx, at.z + nz), BODY_RADIUS, span) == leave
            });
            if !steady {
                continue;
            }
            writeln!(
                out,
                "leave {:?} {:?} {:?} {:?} {:?} -> {}",
                at.x,
                at.z,
                BODY_RADIUS,
                span.feet,
                span.up,
                u8::from(leave)
            )
            .unwrap();
            leaves += 1;
        }

        // Where a body in the air lands (`Terrain::landing_floor`): the floor
        // it comes down onto that it would rest on, where a nudge does not
        // change it. Among the blocks, where that is the floor it first comes
        // down to; and beside the stair with the wall at its corner, where it
        // is not, and the body falls on past a tread to the ground.
        let steady_landing = |at: P2, feet: f32, up: f32| {
            let ask = |at: P2, by: f32| flat.landing_floor(at.x, at.z, feet + by, up);
            let on = ask(at, 0.0);
            let steady = nudges
                .iter()
                .all(|(nx, nz)| ask(p(at.x + nx, at.z + nz), 0.0) == on)
                && [-0.01f32, 0.01].iter().all(|&by| ask(at, by) == on);
            steady.then_some(on)
        };
        let mut landings = 0;
        while landings < 100 {
            let (at, _) = between_blocks(&mut rng, &o);
            let feet = snap3(rng.gen_range(0.0..3.0));
            let up = if rng.gen_bool(0.5) {
                snap3(rng.gen_range(0.0..STEP_UP))
            } else {
                0.0
            };
            let Some(on) = steady_landing(at, feet, up) else {
                continue;
            };
            writeln!(
                out,
                "landing {:?} {:?} {:?} {:?} -> {:?}",
                at.x, at.z, feet, up, on
            )
            .unwrap();
            landings += 1;
        }
        // (So many tries and no more: with the landing rule broken there is no
        // such landing to find, and the test says so and does not run on.)
        let mut past = 0;
        for _ in 0..20_000 {
            if past == 40 {
                break;
            }
            let at = p(
                snap3(rng.gen_range(42.9..43.2)),
                snap3(rng.gen_range(61.75..62.05)),
            );
            let feet = snap3(rng.gen_range(1.0..1.5));
            let up = snap3(rng.gen_range(0.05..STEP_UP));
            let (Some(on), Some(first)) =
                (steady_landing(at, feet, up), steady_floor(at, feet, up))
            else {
                continue;
            };
            // A body beside the wall, not in it, that falls on past its floor.
            let air = Span {
                up,
                ..Span::in_air(feet)
            };
            if !(on < first) || !o.is_free_at(at, BODY_RADIUS, air) {
                continue;
            }
            writeln!(
                out,
                "landing {:?} {:?} {:?} {:?} -> {:?}",
                at.x, at.z, feet, up, on
            )
            .unwrap();
            past += 1;
        }
        assert_eq!(
            past, 40,
            "beside the fixtures' stair a body in the air falls on past the tread it first comes down to"
        );
        // And as a body on foot takes its footing there (`Terrain::body_footing`):
        // a whole step for what it may come onto.
        let mut footings = 0;
        for _ in 0..20_000 {
            if footings == 30 {
                break;
            }
            let at = p(
                snap3(rng.gen_range(42.9..43.2)),
                snap3(rng.gen_range(61.75..62.09)),
            );
            let feet = snap3(rng.gen_range(1.0..1.4));
            let (Some(on), Some(first)) = (
                steady_landing(at, feet, STEP_UP),
                steady_floor(at, feet, STEP_UP),
            ) else {
                continue;
            };
            if !(on < first) || !o.is_free_at(at, BODY_RADIUS, Span::on_foot(feet)) {
                continue;
            }
            writeln!(
                out,
                "landing {:?} {:?} {:?} {:?} -> {:?}",
                at.x, at.z, feet, STEP_UP, on
            )
            .unwrap();
            footings += 1;
        }
        assert_eq!(
            footings, 30,
            "beside the fixtures' stair a body on foot goes on past the tread it first comes down to"
        );
        out
    }

    /// A height to three places, as the fixtures' prisms are.
    fn snap3(v: f32) -> f32 {
        (v * 1000.0).round() / 1000.0
    }

    /// `data/obstacle_rule_fixtures.txt` is what the rule answers today. The
    /// client's check replays the file through its own copy of the rule, so a
    /// change to the rule on one side alone fails here or there. After a
    /// deliberate change, run once with PD_WRITE_FIXTURES=1 and commit the file.
    #[test]
    fn the_rule_fixtures_are_current() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/data/obstacle_rule_fixtures.txt"
        );
        let text = rule_fixtures();
        if std::env::var("PD_WRITE_FIXTURES").as_deref() == Ok("1") {
            std::fs::write(path, &text).unwrap();
        }
        let held = std::fs::read_to_string(path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            held == text,
            "data/obstacle_rule_fixtures.txt is not what the rule answers now; \
             if the rule was changed on purpose, rerun with PD_WRITE_FIXTURES=1, \
             commit the file, and make the same change in the client's \
             scripts/zone/zone_obstacles.gd"
        );
        assert!(text.lines().filter(|l| l.starts_with("step ")).count() == 600);
    }

    #[test]
    fn placing_a_body_stands_it_clear_and_on_the_ground() {
        let ground = super::super::terrain::Terrain::flat(20, 20.0, 0.0);
        let o = yard();
        let put = o.place(
            &ground,
            Vec3f {
                x: 6.0,
                y: 37.0,
                z: 0.0,
            },
        );
        assert!((put.x - (5.0 - BODY_RADIUS)).abs() < 1e-3 && put.z.abs() < 1e-4);
        assert_eq!(put.y, 0.0, "on the ground, whatever height it was given");
        let free = Vec3f {
            x: -3.0,
            y: 0.0,
            z: -3.0,
        };
        assert_eq!(o.place(&ground, free).into_tuple(), free.into_tuple());
    }

    /// Half way up a stair the treads above are walls to a body on the level and the
    /// floor over it stands at its head, so it was taken for shut in and put down
    /// elsewhere: a login or a resurrection there came out in the next room
    /// (2026-12-23). A flight up through a well in the floor over it, all walled in.
    #[test]
    fn a_body_on_a_stair_is_put_back_where_it_stood() {
        let tread = |k: u32| (0.205 * k as f32, 0.166 * (k + 1) as f32);
        let mut solids = vec![
            Prism::rect(-4.0, -0.8, 8.0, -0.5, -1.0, 8.0),
            Prism::rect(-4.0, 0.5, 8.0, 0.8, -1.0, 8.0),
            Prism::rect(-4.3, -0.8, -4.0, 0.8, -1.0, 8.0),
            Prism::rect(8.0, -0.8, 8.3, 0.8, -1.0, 8.0),
            deck(-4.0, -0.5, 0.5, 0.5, 2.768, 2.988),
            deck(3.6, -0.5, 8.0, 0.5, 2.768, 2.988),
        ];
        solids.extend((0..18).map(|k| {
            let (x, top) = tread(k);
            deck(x, -0.5, x + 0.235, 0.5, -1.0, top)
        }));
        let ground = super::super::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(
            std::sync::Arc::new(Obstacles::from_prisms(&solids).unwrap()),
        );
        let o = ground.obstacles();
        let mut boxed_in = 0;
        for k in 0..18 {
            let (x, y) = tread(k);
            let at = Vec3f {
                x: x + 0.1,
                y,
                z: 0.05,
            };
            boxed_in += usize::from(!o.can_leave_at(P2::of(at), BODY_RADIUS, Span::on_foot(y)));
            for put in [o.place(&ground, at), o.place_player(&ground, at)] {
                assert_eq!(put.into_tuple(), at.into_tuple(), "tread {k}");
            }
        }
        assert!(
            boxed_in > 3,
            "no tread is boxed in on the level: {boxed_in}"
        );
    }

    /// One asked for inside a chest beside a wall is put on the chest's own side of
    /// the wall, though the ground behind the wall is nearer.
    #[test]
    fn a_body_put_somewhere_is_not_put_behind_the_wall_beside_it() {
        let solids = [
            Prism::rect(-8.0, -0.2, 8.0, 0.0, 0.0, 3.0),
            Prism::rect(-0.5, 0.0, 0.5, 1.0, 0.0, 1.5),
        ];
        let ground = super::super::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(
            std::sync::Arc::new(Obstacles::from_prisms(&solids).unwrap()),
        );
        let asked = Vec3f {
            x: 0.0,
            y: 0.0,
            z: 0.1,
        };
        let o = ground.obstacles();
        for put in [o.place(&ground, asked), o.place_player(&ground, asked)] {
            assert!(put.z > 0.0 && put.xz_distance_to(asked) < 1.5, "{put:?}");
        }
    }

    /// One asked for inside a block a later build stood there, with a top a body stands
    /// on over head height, is put beside it on the ground it stood on: a body is put
    /// back within a step of its feet, never up on what stands over it.
    #[test]
    fn a_body_found_inside_a_block_is_not_put_up_on_it() {
        let solids = [deck(-1.5, -1.5, 1.5, 1.5, 0.0, 2.5)];
        let ground = super::super::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(
            std::sync::Arc::new(Obstacles::from_prisms(&solids).unwrap()),
        );
        let asked = Vec3f {
            x: 0.2,
            y: 0.0,
            z: 0.0,
        };
        let o = ground.obstacles();
        for put in [o.place(&ground, asked), o.place_player(&ground, asked)] {
            assert!(put.y < 0.5, "put up on it: {put:?}");
            assert!(
                o.is_free_at(P2::of(put), BODY_RADIUS, Span::on_foot(put.y)),
                "inside it yet: {put:?}"
            );
        }
    }

    /// The search for a way out of a spot costs no more than its allowance, however
    /// much there is to search. A closed room 2.8 m across is too small to walk
    /// about in and far too big to search to its last corner in a tick: a body
    /// asked for in the middle of it is put outside, and all the searches of that
    /// placement together walked no further than the spot's allowance and its
    /// neighbours', and tried no more spots by straight walks than they may.
    /// Before there was an allowance this one placement walked 800,000 steps.
    #[test]
    fn a_search_for_a_way_out_costs_no_more_than_its_allowance() {
        let solids = [
            Prism::rect(-1.7, -1.7, 1.7, -1.4, 0.0, 4.0),
            Prism::rect(-1.7, 1.4, 1.7, 1.7, 0.0, 4.0),
            Prism::rect(-1.7, -1.4, -1.4, 1.4, 0.0, 4.0),
            Prism::rect(1.4, -1.4, 1.7, 1.4, 0.0, 4.0),
        ];
        let ground = super::super::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(
            std::sync::Arc::new(Obstacles::from_prisms(&solids).unwrap()),
        );
        let o = ground.obstacles();
        let asked = Vec3f {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        };
        for player in [false, true] {
            SPENT.with(|s| s.set((0, 0)));
            let put = if player {
                o.place_player(&ground, asked)
            } else {
                o.place(&ground, asked)
            };
            let (walked, straight) = SPENT.with(Cell::get);
            assert!(
                walked <= u64::from(CLIMB_WALK + CLIMB_WALK_NEAR),
                "walked {walked} steps (a player: {player})"
            );
            assert!(
                straight <= u64::from(2 * STRAIGHT_TRIES),
                "{straight} spots tried by straight walks (a player: {player})"
            );
            // It did look: the room is not known to be closed for less.
            assert!(walked > 4_000, "walked only {walked} steps");
            assert!(
                put.x.abs().max(put.z.abs()) >= 1.7 + BODY_RADIUS - 0.01,
                "left in the room: {put:?}"
            );
            assert!(
                o.is_free_at(P2::of(put), BODY_RADIUS, Span::on_foot(put.y)),
                "in a wall: {put:?}"
            );
        }
    }

    /// A body in a shut room, hard against its thin wall from the inside. No
    /// straight way leads out through that wall (its middle is not in it), so
    /// the first look, at the spots a straight way leads to, finds only the room
    /// it cannot leave. The second look, at every spot, puts it just outside the
    /// wall: the nearest spots there are, which the first look never weighed.
    /// (Left out of the second look, it is put a ring further off.)
    #[test]
    fn a_body_against_the_wall_of_a_shut_room_is_put_just_outside_it() {
        let solids = [
            Prism::rect(-1.7, -1.7, 1.7, -1.4, 0.0, 4.0),
            Prism::rect(-1.7, 1.4, 1.7, 1.45, 0.0, 4.0),
            Prism::rect(-1.7, -1.4, -1.4, 1.45, 0.0, 4.0),
            Prism::rect(1.4, -1.4, 1.7, 1.45, 0.0, 4.0),
        ];
        let ground = super::super::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(
            std::sync::Arc::new(Obstacles::from_prisms(&solids).unwrap()),
        );
        let o = ground.obstacles();
        let asked = Vec3f {
            x: 0.0,
            y: 0.0,
            z: 1.2,
        };
        for player in [false, true] {
            let put = if player {
                o.place_player(&ground, asked)
            } else {
                o.place(&ground, asked)
            };
            assert!(
                put.z >= 1.45 + BODY_RADIUS - 0.01,
                "left in the room: {put:?} (a player: {player})"
            );
            // The third ring is the first with room past the wall, and only
            // on the wall's side of it.
            assert!(
                put.xz_distance_to(asked) <= 3.0 * CLEAR_RING_STEP + 0.01,
                "put further off than the nearest spot outside: {put:?} (a player: {player})"
            );
            assert!(
                o.is_free_at(P2::of(put), BODY_RADIUS, Span::on_foot(put.y)),
                "in a wall: {put:?}"
            );
        }
    }

    /// A player's body has room in a pocket a later build has closed round it, and is
    /// put out of it: it could neither walk nor jump away.
    #[test]
    fn a_player_left_in_a_pocket_is_put_out_of_it() {
        let solids = [
            Prism::rect(-1.0, -1.0, 1.0, -0.7, 0.0, 3.0),
            Prism::rect(-1.0, 0.7, 1.0, 1.0, 0.0, 3.0),
            Prism::rect(-1.0, -0.7, -0.7, 0.7, 0.0, 3.0),
            Prism::rect(0.7, -0.7, 1.0, 0.7, 0.0, 3.0),
        ];
        let ground = super::super::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(
            std::sync::Arc::new(Obstacles::from_prisms(&solids).unwrap()),
        );
        let left_at = Vec3f {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        };
        let o = ground.obstacles();
        assert!(o.is_free_at(P2::of(left_at), BODY_RADIUS, Span::on_foot(0.0)));
        let put = o.place_player(&ground, left_at);
        assert!(put.x.abs().max(put.z.abs()) > 1.39, "{put:?}");
    }

    /// The walk soak's find of 2026-12-10: a body put down where it would
    /// come to rest on a low step, under a deck too low over the step for its
    /// head, is put somewhere else, even when asked with a height under the
    /// ground (the step is then above that height, but the body is lifted
    /// onto it the next tick all the same).
    #[test]
    fn a_body_is_not_put_where_it_would_be_lifted_into_a_deck() {
        let o = Obstacles::from_prisms(&[
            deck(0.0, -1.0, 2.0, 1.0, 9.0, 10.3),
            deck(-1.0, -2.0, 3.0, 2.0, 12.2, 12.5),
        ])
        .unwrap();
        let ground = super::super::terrain::Terrain::flat(20, 20.0, 10.0)
            .with_obstacles(std::sync::Arc::new(o));
        let put = ground.obstacles().place(
            &ground,
            Vec3f {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
        );
        let on_the_step = (0.0..=2.0).contains(&put.x) && (-1.0..=1.0).contains(&put.z);
        assert!(!on_the_step, "put on the step under the deck: {put:?}");
        assert_eq!(put.y, 10.0, "on the ground beside it: {put:?}");
    }

    /// A body put inside a solid at a cliff's foot is put on the ground it came
    /// from, never on the ground above the cliff, even when that is nearer (the
    /// zone's edge, measured 2026-12-10: the top of the cliff at the mountains'
    /// foot is outside the zone). Flat ground at 0 to z = 0, a face of 30 m to
    /// z = 10, a plateau at 30 beyond; a rock across the foot from z = -15 to
    /// 10.5, so from z = -0.5 the plateau's free edge (11.4 m) is nearer than the
    /// low ground's (14.9 m).
    #[test]
    fn a_body_put_out_of_a_rock_at_a_cliff_foot_is_not_put_on_the_cliff_top() {
        let gs = 6;
        let mut heights = vec![0.0; (gs + 1) * (gs + 1)];
        for iz in 4..=gs {
            for ix in 0..=gs {
                heights[iz * (gs + 1) + ix] = 30.0;
            }
        }
        let rock =
            Obstacles::from_prisms(&[Prism::rect(-30.0, -15.0, 30.0, 10.5, -1.0, 40.0)]).unwrap();
        let ground = super::super::terrain::Terrain::from_heights(gs, 10.0, [0.0; 3], 0.0, heights)
            .unwrap()
            .with_obstacles(std::sync::Arc::new(rock));
        let put = ground.obstacles().place(
            &ground,
            Vec3f {
                x: 0.0,
                y: 0.0,
                z: -0.5,
            },
        );
        assert!(put.y < 1.0, "put on the cliff top: {put:?}");
        assert!(
            put.z < -15.0,
            "put beside the rock on the low ground: {put:?}"
        );
        assert!(ground.walks_to(p(0.0, -0.5), p(put.x, put.z)));
        assert!(
            !ground.walks_to(p(0.0, -0.5), p(0.0, 11.0)),
            "the face is no walk"
        );
        assert!(ground.walks_to(p(0.0, 11.0), p(0.0, -0.5)), "down it is");
    }

    #[test]
    fn the_compiled_obstacles_parse_and_their_hash_matches() {
        let o = compiled();
        assert!(o.len() > 1000, "the zone has {} prisms", o.len());
        assert!(o.walk_count() > 1000);
        assert_eq!(o.hash_hex().len(), 12);
        // The starter spawn is free ground.
        assert!(o.is_free(p(0.0, 0.0), BODY_RADIUS));
        // The dist helper used by other tests agrees with the rule on a wall.
        let wall = Obstacles::from_prisms(&[Prism::rect(5.0, -5.0, 15.0, 5.0, 0.0, 4.0)]).unwrap();
        let r = wall.resolve(p(4.0, 4.9), p(4.9, 5.2), BODY_RADIUS);
        assert!(dist_to_rect(p(r.x, r.z), 5.0, -5.0, 15.0, 5.0) >= BODY_RADIUS - 2e-3);
    }
}
