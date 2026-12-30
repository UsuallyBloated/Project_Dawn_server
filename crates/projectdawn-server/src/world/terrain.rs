//! The server's ground (the height model, `docs/design/server_height_model.md`,
//! 2026-11-03). The client's `TerrainMesh` triangles and `Floor` plane, written
//! by `tools/export_terrain.gd` into `data/terrain.toml` and compiled in, so the
//! binary carries its own ground and samples exactly the surface the client
//! walks on: the same corners, the same diagonal, the same floor. Three
//! questions are answered here: how high the ground is at a point (`ground`),
//! whether a player may step from here to there (`slope_ok`), and whether two
//! points can see each other across it (`can_see`). Every answer is total: a
//! non-finite input gets the floor, a refused step, no sight.
//!
//! The ground also carries what stands on it (`obstacles`, `obstacles.rs`):
//! none for a terrain built on its own, the zone's for the world's. Sight is
//! asked here once for both, so nothing that asks whether two points see each
//! other can forget the trees and the walls.

use super::connection::Vec3f;
use super::flight_map::FlightMap;
use super::obstacles::{Obstacles, Span, BODY_HEIGHT, BODY_RADIUS, OVER_SLACK, P2, STEP_UP};
use super::water::Waters;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::{Arc, OnceLock};

const TERRAIN_TOML: &str = include_str!("../../data/terrain.toml");

/// The steepest ground a player may step up, in degrees: the client's
/// `floor_max_angle` (55) plus a margin, so an honest body, which its own
/// collider stopped first, is never refused.
pub const SLOPE_LIMIT_DEG: f32 = 60.0;
/// Slack on the slope rule, as a fraction of the allowed rise, for float
/// rounding. Relative, never a fixed height per step: a fixed centimetre a
/// tick would let a forged client climb any face at 20 cm/s with steps too
/// short to be measured against it (the review of 2026-11-04). NOT the
/// client's 0.5 m floor snap either: snapping keeps a body on the ground going
/// down, and half a metre allowed on every tick would be a vertical wall at
/// 10 m/s.
pub const SLOPE_SLACK: f32 = 0.001;
/// How high above the ground both ends of a sight line are taken: chest height
/// for a human, head height for a gnome, above a rat entirely. One constant for
/// everything until creatures carry a height; the same at both ends, so sight
/// is symmetric.
pub const LOS_HEIGHT: f32 = 1.2;
/// How near its feet a standable top must be for a body to be standing on
/// it (`Terrain::deck_at`), metres: rounding.
pub const DECK_EPS: f32 = 0.02;
/// How far under a top a body has come down past it (`body_floor`): the
/// obstacle file's own millimetre, so no other top lies between.
pub const PAST_A_TOP: f32 = 0.001;
/// The longest piece `walks_to` takes along its line: a twentieth of the zone's
/// 10 m cell, so no face is stepped over between two pieces.
pub const WALK_PIECE: f32 = 0.5;
/// The longest piece `walk_reaches` takes along its line: short enough that a
/// piece climbs no more than one tread of a stair.
pub const REACH_PIECE: f32 = 0.25;

/// A sight line this far under the ground still sees, so a cast along flat
/// ground never fails on rounding.
pub const LOS_TOLERANCE: f32 = 0.01;

/// What `terrain.toml` carries. `heights` is row-major by z then x, as the
/// client's `TerrainMesh.heights` is; `hash` is the SHA-256 of the canonical
/// bytes (`Terrain::hash_hex`), written by the exporter and checked at parse,
/// so a hand edit is refused.
#[derive(Deserialize)]
struct Parsed {
    grid_size: usize,
    cell_size: f32,
    origin: [f32; 3],
    floor_y: f32,
    heights: Vec<f32>,
    hash: String,
}

#[derive(Debug, Clone)]
pub struct Terrain {
    grid_size: usize,
    cell_size: f32,
    origin: Vec3f,
    floor_y: f32,
    heights: Vec<f32>,
    /// What stands on this ground (`with_obstacles`); nothing, for a terrain
    /// built on its own.
    obstacles: Arc<Obstacles>,
    /// The still water lying on this ground (`with_waters`); none, for a
    /// terrain built on its own.
    waters: Arc<Waters>,
    /// Where a rider may fly and land (`flight_map.rs`), read from this
    /// ground and its waters the first time a rider asks.
    flight: std::sync::OnceLock<Arc<FlightMap>>,
    /// Where a land creature's feet walk on this ground (`routes.rs`), when
    /// a map made from exactly this ground, what stands on it and its waters
    /// has been handed to it (`with_routes`); none, otherwise.
    routes: Option<Arc<super::routes::Routes>>,
}

/// Where one tick of a player's movement ends (`Terrain::player_step`), and
/// whether the slope rule refused it.
#[derive(Debug, Clone, Copy)]
pub struct Step {
    /// The player's position after the tick, standing on the ground.
    pub pos: Vec3f,
    /// The slope rule refused the step and `pos` is where the player stood.
    /// An honest client's own collider stops it at such a face first, so a
    /// refusal is counted on the `world health` line (`health.rs`).
    pub refused: bool,
}

impl Step {
    fn taken(pos: Vec3f) -> Self {
        Step {
            pos,
            refused: false,
        }
    }
}

impl Terrain {
    /// A terrain from its parts, checked: a grid of at least one cell with a
    /// positive cell size, `(grid_size + 1)²` finite heights.
    pub fn from_heights(
        grid_size: usize,
        cell_size: f32,
        origin: [f32; 3],
        floor_y: f32,
        heights: Vec<f32>,
    ) -> Result<Self, String> {
        let origin = Vec3f {
            x: origin[0],
            y: origin[1],
            z: origin[2],
        };
        if grid_size == 0 {
            return Err("grid_size must be at least 1".into());
        }
        if !(cell_size.is_finite() && cell_size > 0.0) {
            return Err(format!(
                "cell_size must be a positive number, not {cell_size}"
            ));
        }
        let want = (grid_size + 1) * (grid_size + 1);
        if heights.len() != want {
            return Err(format!(
                "a {grid_size}x{grid_size} grid needs {want} heights, the file has {}",
                heights.len()
            ));
        }
        if !(origin.x.is_finite() && origin.y.is_finite() && origin.z.is_finite()) {
            return Err("origin must be finite".into());
        }
        if !floor_y.is_finite() {
            return Err("floor_y must be finite".into());
        }
        if let Some(i) = heights.iter().position(|h| !h.is_finite()) {
            return Err(format!("height {i} is not finite"));
        }
        Ok(Self {
            grid_size,
            cell_size,
            origin,
            floor_y,
            heights,
            obstacles: Arc::new(Obstacles::empty()),
            waters: Arc::new(Waters::empty()),
            flight: std::sync::OnceLock::new(),
            routes: None,
        })
    }

    /// The same ground with `waters` lying on it. The compiled ground carries
    /// the compiled waters; a ground a test builds has none unless it asks.
    pub fn with_waters(mut self, waters: Arc<Waters>) -> Self {
        self.waters = waters;
        // The flight map reads the waters; one read before them is stale.
        self.flight = std::sync::OnceLock::new();
        // And a route map is a map of the ground with its old waters.
        self.routes = None;
        self
    }

    /// Where an air vehicle may fly and a body may be set down (`flight_map.rs`),
    /// read from the settlements (where the roam map is read from too) the
    /// first time it is asked for; from its middle on a ground that has none
    /// of them on it (a test's small plate).
    pub fn flight_map(&self) -> &FlightMap {
        self.flight.get_or_init(|| {
            let mut from: Vec<(f32, f32)> = super::roam::SETTLEMENTS
                .into_iter()
                .filter(|&(x, z)| self.on_plate(x, z))
                .collect();
            if from.is_empty() {
                let (x, z) = self.min_corner();
                let half = self.extent() * 0.5;
                from.push((x + half, z + half));
            }
            Arc::new(FlightMap::build(self, &from))
        })
    }

    /// The still water on this ground.
    pub fn waters(&self) -> &Waters {
        &self.waters
    }

    /// The level of the water over (x, z), where there is any (world/water.rs).
    pub fn water_level(&self, x: f32, z: f32) -> Option<f32> {
        self.waters.level_over(x, z, self.ground(x, z))
    }

    /// The height a floating body's feet ride at over (x, z): `Some` where the
    /// water is swimming depth, `None` where it is waded or dry.
    pub fn float_height(&self, x: f32, z: f32) -> Option<f32> {
        self.waters.float_height(x, z, self.ground(x, z))
    }

    /// A river's current over (x, z), metres a second along x and z; nothing
    /// off a river (world/water.rs).
    pub fn current(&self, x: f32, z: f32) -> (f32, f32) {
        self.waters.current_at(x, z, self.ground(x, z))
    }

    /// How steeply the water's surface falls over (x, z): a river's fall
    /// along its line; nothing off a river (world/water.rs).
    pub fn water_grade(&self, x: f32, z: f32) -> f32 {
        self.waters.grade_at(x, z, self.ground(x, z))
    }

    /// The same ground with `obstacles` standing on it: what the world runs
    /// on. `can_see` then looks through them as well as over the hills.
    pub fn with_obstacles(mut self, obstacles: Arc<Obstacles>) -> Self {
        self.obstacles = obstacles;
        // A route map is a map of the ground with what stood on it before:
        // it is handed over again, after this, when it still holds
        // (`with_routes`).
        self.routes = None;
        self
    }

    /// The same ground with the map of where a land creature's feet walk on
    /// it (`routes.rs`). Only a map made from this ground, what stands on it
    /// and its waters belongs here (`routes::file::for_ground` hands out no
    /// other); changing either afterwards drops it.
    pub fn with_routes(mut self, routes: Arc<super::routes::Routes>) -> Self {
        self.routes = Some(routes);
        self
    }

    /// The route map of this ground, where it has one.
    pub fn routes(&self) -> Option<&super::routes::Routes> {
        self.routes.as_deref()
    }

    /// What stands on this ground.
    pub fn obstacles(&self) -> &Obstacles {
        &self.obstacles
    }

    /// The same, to keep (the roam map holds its own handle).
    pub fn obstacles_handle(&self) -> Arc<Obstacles> {
        self.obstacles.clone()
    }

    /// A flat terrain at the floor: what today's world is.
    pub fn flat(grid_size: usize, cell_size: f32, floor_y: f32) -> Self {
        Self::from_heights(
            grid_size,
            cell_size,
            [0.0; 3],
            floor_y,
            vec![floor_y; (grid_size + 1) * (grid_size + 1)],
        )
        .unwrap_or_else(|e| unreachable!("a flat terrain is always valid: {e}"))
    }

    /// Parses the exporter's TOML and checks its hash against the contents.
    pub fn parse(text: &str) -> Result<Self, String> {
        let parsed: Parsed = toml::from_str(text).map_err(|e| e.to_string())?;
        let terrain = Self::from_heights(
            parsed.grid_size,
            parsed.cell_size,
            parsed.origin,
            parsed.floor_y,
            parsed.heights,
        )?;
        let stored = parsed.hash.trim().to_ascii_lowercase();
        if stored != terrain.hash_hex() {
            return Err(format!(
                "the hash ({stored}) does not match the heights ({}): terrain.toml was edited by hand; regenerate it with tools/export_terrain.gd",
                terrain.hash_hex()
            ));
        }
        Ok(terrain)
    }

    pub fn grid_size(&self) -> usize {
        self.grid_size
    }

    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    pub fn floor_y(&self) -> f32 {
        self.floor_y
    }

    /// World x and z of the grid's first vertex (its lowest x and z corner).
    pub fn min_corner(&self) -> (f32, f32) {
        let half = self.half();
        (self.origin.x - half, self.origin.z - half)
    }

    /// One line for the boot log: which ground this binary runs.
    pub fn describe(&self) -> String {
        let short: String = self.hash_hex().chars().take(12).collect();
        format!(
            "{}x{} cells of {} m, floor {}, hash {short}",
            self.grid_size, self.grid_size, self.cell_size, self.floor_y
        )
    }

    /// The canonical bytes the hash covers: the grid as a u32, then every
    /// float as its IEEE-754 bits, little-endian. The exporter builds the same
    /// bytes from the scene, so the two hashes agree exactly whatever either
    /// side's float formatting does.
    fn canonical_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(24 + 4 * self.heights.len());
        bytes.extend_from_slice(&(self.grid_size as u32).to_le_bytes());
        bytes.extend_from_slice(&self.cell_size.to_le_bytes());
        for v in [self.origin.x, self.origin.y, self.origin.z, self.floor_y] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        for h in &self.heights {
            bytes.extend_from_slice(&h.to_le_bytes());
        }
        bytes
    }

    /// SHA-256 of the canonical bytes, lowercase hex. Not a tamper seal (the
    /// lockstep check is the guard): an identity for the boot line, and a
    /// refusal for a file someone edited by hand.
    pub fn hash_hex(&self) -> String {
        let digest = Sha256::digest(self.canonical_bytes());
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn vertex(&self, ix: usize, iz: usize) -> f32 {
        self.heights[iz * (self.grid_size + 1) + ix]
    }

    fn half(&self) -> f32 {
        self.grid_size as f32 * self.cell_size * 0.5
    }

    /// World XZ to grid-local coordinates, where the first vertex is (0, 0)
    /// and the last is (extent, extent).
    fn local(&self, x: f32, z: f32) -> (f32, f32) {
        let half = self.half();
        (x - self.origin.x + half, z - self.origin.z + half)
    }

    /// The mesh's height at a point, or `None` outside its extent (and for a
    /// non-finite point). Inside, the plane through the three corners of the
    /// triangle the point is in, the client's own triangles: each cell is split
    /// on the diagonal from (x1, z0) to (x0, z1).
    pub fn mesh_height(&self, x: f32, z: f32) -> Option<f32> {
        let (lx, lz) = self.local(x, z);
        self.mesh_height_local(lx, lz)
    }

    fn extent(&self) -> f32 {
        self.grid_size as f32 * self.cell_size
    }

    /// The cell a grid-local point is in and where it sits inside it, or
    /// `None` outside the grid (and for a non-finite point). The one place
    /// that decides which triangle a point belongs to: the height and the
    /// slope are both read off it.
    fn cell(&self, lx: f32, lz: f32) -> Option<Cell> {
        let extent = self.extent();
        if !(lx >= 0.0 && lx <= extent && lz >= 0.0 && lz <= extent) {
            return None;
        }
        let fx = lx / self.cell_size;
        let fz = lz / self.cell_size;
        // The far edge belongs to the last cell.
        let cx = (fx.floor() as usize).min(self.grid_size - 1);
        let cz = (fz.floor() as usize).min(self.grid_size - 1);
        Some(Cell {
            u: fx - cx as f32,
            v: fz - cz as f32,
            h00: self.vertex(cx, cz),
            h10: self.vertex(cx + 1, cz),
            h01: self.vertex(cx, cz + 1),
            h11: self.vertex(cx + 1, cz + 1),
        })
    }

    fn mesh_height_local(&self, lx: f32, lz: f32) -> Option<f32> {
        let c = self.cell(lx, lz)?;
        let h = if c.lower() {
            c.h00 + c.u * (c.h10 - c.h00) + c.v * (c.h01 - c.h00)
        } else {
            c.h11 + (1.0 - c.u) * (c.h01 - c.h11) + (1.0 - c.v) * (c.h10 - c.h11)
        };
        Some(self.origin.y + h)
    }

    /// The ground under a point: the mesh where it is above the floor, the
    /// floor everywhere else (past the mesh's edge, in a valley the floor
    /// fills, and for a non-finite point).
    pub fn ground(&self, x: f32, z: f32) -> f32 {
        let (lx, lz) = self.local(x, z);
        self.ground_local(lx, lz)
    }

    fn ground_local(&self, lx: f32, lz: f32) -> f32 {
        self.mesh_height_local(lx, lz)
            .map_or(self.floor_y, |h| h.max(self.floor_y))
    }

    /// The ground for a point computed along a line: a coordinate that
    /// rounding left a hair outside the grid's edge is taken as on it. At the
    /// edge the ground drops from the mesh to the floor, so a sample meant for
    /// the edge (where a sight line crosses it) must read the mesh's side.
    fn ground_snapped(&self, x: f32, z: f32) -> f32 {
        let (lx, lz) = self.local(x, z);
        let extent = self.extent();
        let eps = self.cell_size * 1e-4;
        let snap = |v: f32| {
            if v < 0.0 && v > -eps {
                0.0
            } else if v > extent && v < extent + eps {
                extent
            } else {
                v
            }
        };
        self.ground_local(snap(lx), snap(lz))
    }

    /// Whether (x, z) is on the plate: within the mesh's extent, its edge
    /// included, by the mesh's own test (`cell`), so a point on the plate has
    /// the mesh under it. Never for a coordinate that is not finite.
    pub fn on_plate(&self, x: f32, z: f32) -> bool {
        let (lx, lz) = self.local(x, z);
        let extent = self.extent();
        lx >= 0.0 && lx <= extent && lz >= 0.0 && lz <= extent
    }

    /// Whether a move from `from` to (x, z) takes a body off the plate it
    /// stands on.
    pub fn leaves_plate(&self, from: Vec3f, x: f32, z: f32) -> bool {
        self.on_plate(from.x, from.z) && !self.on_plate(x, z)
    }

    /// Where a body that stood at `from` may be when its step asks for
    /// (x, z): at the plate's edge if the step would carry it off the plate,
    /// what is left of the step running along the edge. Past the mesh the
    /// ground is the floor, on the zone's own ground a drop of the mountains'
    /// whole height onto land that is no part of the map, where a corpse
    /// could be reached by nobody (a GM's was, 2026-11-30). The edge holds
    /// from the inside only: a body already off the plate is left alone and
    /// is never moved onto it. A target that is not finite holds the body
    /// where it is.
    pub fn hold_to_plate(&self, from: Vec3f, x: f32, z: f32) -> (f32, f32) {
        if !self.leaves_plate(from, x, z) {
            return (x, z);
        }
        if !(x.is_finite() && z.is_finite()) {
            return (from.x, from.z);
        }
        self.clamp_to_plate(x, z)
    }

    /// The nearest point to (x, z) on the plate (the mesh's extent): where a
    /// GM's flight is held, free to cross the mountains to the plate's edge
    /// and never past it, and where `hold_to_plate` stops a step. A coordinate
    /// that is not finite comes back as the plate's middle. The result is on
    /// the mesh (`on_plate`) for an origin and a size that add up exactly, as
    /// every ground in use does; `the_plates_edge_is_on_the_mesh` holds the
    /// compiled ground and the test grounds to it.
    pub fn clamp_to_plate(&self, x: f32, z: f32) -> (f32, f32) {
        let half = self.half();
        let hold = |v: f32, mid: f32| {
            if v.is_finite() {
                v.clamp(mid - half, mid + half)
            } else {
                mid
            }
        };
        (hold(x, self.origin.x), hold(z, self.origin.z))
    }

    /// The same XZ, standing on the ground.
    pub fn ground_vec(&self, pos: Vec3f) -> Vec3f {
        Vec3f {
            x: pos.x,
            y: self.ground(pos.x, pos.z),
            z: pos.z,
        }
    }

    /// The floor under `(x, z)` for a body whose feet are at `y`: the higher
    /// of the ground and the top of a standable solid there no more than `up`
    /// over the feet (`Obstacles::stand_top`; docs/design/standing_on_scenery.md).
    /// A body on foot asks with `STEP_UP` (it steps onto a stair), a body in
    /// the air with nothing (it lands on a top it comes down onto, never one
    /// above it). The ground for a point or a height that is not a number.
    /// The shape of TrinityCore's `Map::GetHeight`: the floor is asked with
    /// the body's own height in the question.
    pub fn support(&self, x: f32, z: f32, y: f32, up: f32) -> f32 {
        let ground = self.ground(x, z);
        match self.obstacles.stand_top(P2::new(x, z), y + up) {
            Some(top) if top > ground => top,
            _ => ground,
        }
    }

    /// The floor of a player's body over `(x, z)`, its width counted: the lowest
    /// it has room to come down to from `y`. That is `support`'s, under its
    /// middle, or a higher top its rim is over where it does not fit beside it:
    /// between two crates half a body apart there is no floor for it, so it runs
    /// from one to the other, and a jump comes down on them. `has_room` is asked
    /// from each height where a top near it comes into its way to the next, and a
    /// top within a step of the floor asked for is in nobody's way there. And it
    /// has room standing there, asked as the next tick will ask it (`Span::on_foot`):
    /// on its way down a top a hair more than a step over the floor is no wall
    /// to it (`Span::over_floor`'s slack), on its feet there it is one. Where the
    /// body has room to come down to none of them, the highest.
    ///
    /// So a body has room wherever a tick brings it. Let down into a place with
    /// none, it was next moved by the search for a buried body, which put one
    /// that had jumped on a stair out in the street, through the wall of the
    /// house (2026-12-23).
    pub fn body_floor(&self, x: f32, z: f32, y: f32, up: f32) -> f32 {
        let floor = self.support(x, z, y, up);
        let p = P2::new(x, z);
        let over = floor + STEP_UP;
        let rim = self.obstacles.rim_tops(p, BODY_RADIUS, over, y + up);
        let Some(&highest) = rim.first() else {
            return floor;
        };
        // What a push could bring it against stands within a body's width.
        let in_its_way = self
            .obstacles
            .rim_tops(p, 2.0 * BODY_RADIUS, over, y + OVER_SLACK);
        let comes_down_to = |to: f32| {
            // From its own height, then from just past each top, as far as the
            // next; and on its feet at the end of it.
            let mut from = y.max(to);
            in_its_way
                .iter()
                .copied()
                .take_while(|&top| top > to + STEP_UP)
                .chain(std::iter::once(to))
                .all(|next| {
                    let room = self.has_room(p, Span::over_floor(from, to), next, to);
                    from = next - PAST_A_TOP;
                    room
                })
                && self.has_room(p, Span::on_foot(to), to, to)
        };
        std::iter::once(floor)
            .chain(rim.iter().rev().copied())
            .find(|&to| comes_down_to(to))
            .unwrap_or(highest)
    }

    /// The floor a body over `(x, z)` with its feet at `y` comes to, in the air
    /// or by a step (`body_floor`), which is one it rests on: a top the standing
    /// rule would let it down from in its next tick (`body_floor`, asked from
    /// that top) is no landing and no footing, and it goes on past it to where
    /// it would be let down to.
    ///
    /// The two can differ: on its way down a body headed for the ground is
    /// stopped by the side of a top that one headed for a tread just under it
    /// steps over, so the tread is where it comes to; standing on the tread it
    /// has that top a step over its feet, no wall, and room to come down.
    /// (Falling past the side of a stair, hard against a block, a body landed
    /// on the edge of a tread for one tick and dropped the last metre in the
    /// next: one fall counted as two, and a body at rest where nothing rests.
    /// And stepping off a stack of crates, one was set down a hand lower on a
    /// top under its rim, to be let down from it a tick later. The fuzzer,
    /// 2026-12-24, twice.)
    pub fn landing_floor(&self, x: f32, z: f32, y: f32, up: f32) -> f32 {
        let mut floor = self.body_floor(x, z, y, up);
        // (Lower every time, and there are only so many tops under a rim.)
        for _ in 0..crate::world::obstacles::PLACE_STEPS {
            let rests_on = self.body_floor(x, z, floor, DECK_EPS);
            if !(rests_on < floor - DECK_EPS) {
                break;
            }
            floor = rests_on;
        }
        floor
    }

    /// Whether a body over `p` filling `span`, on its way to `floor`, has room as
    /// far down as `next` among what stands there, or a push off what its rim is
    /// over makes it some: on the plate, over ground no higher than that or a
    /// step over the floor, and with room for its head there.
    fn has_room(&self, p: P2, span: Span, next: f32, floor: f32) -> bool {
        let room = self.obstacles.room_at(p, BODY_RADIUS, span);
        room.is_some_and(|q| {
            let at = |p: P2, y: f32| Vec3f { x: p.x, y, z: p.z };
            let down = at(p, floor);
            q == p
                || (self.ground(q.x, q.z) <= next.max(floor + STEP_UP)
                    && !self.leaves_plate(down, q.x, q.z)
                    && !self
                        .head_meets_underside(down, at(q, self.support(q.x, q.z, floor, STEP_UP))))
        })
    }

    /// `pos` on its floor (`support`).
    pub fn support_vec(&self, pos: Vec3f, up: f32) -> Vec3f {
        Vec3f {
            x: pos.x,
            y: self.support(pos.x, pos.z, pos.y, up),
            z: pos.z,
        }
    }

    /// The top of the standable solid a body with its feet at `y` over
    /// `(x, z)` stands on, if it stands on one (within `DECK_EPS` of the
    /// feet, and above the ground there): `None` on the ground.
    pub fn deck_at(&self, x: f32, z: f32, y: f32) -> Option<f32> {
        let top = self.obstacles.stand_top(P2::new(x, z), y + DECK_EPS)?;
        (top >= y - DECK_EPS && top > self.ground(x, z)).then_some(top)
    }

    /// Whether a body on foot at `at` stands on a solid's top, its middle over
    /// it or its rim held up by it (`body_floor`), and not on the ground.
    pub fn on_a_top(&self, at: Vec3f) -> bool {
        let floor = self.body_floor(at.x, at.z, at.y, DECK_EPS);
        floor >= at.y - DECK_EPS && floor > self.ground(at.x, at.z)
    }

    /// Whether a player may step from `from` to `to` in one tick: the rise
    /// between the two grounds is at most the run times `tan(SLOPE_LIMIT_DEG)`,
    /// with `SLOPE_SLACK` of that for rounding, and a step that rises does not
    /// land on ground steeper than that, going up it. An angle, whatever the
    /// step's length, so a step too short to measure climbs nothing. Downhill
    /// is always allowed; a non-finite step never is.
    ///
    /// The second half is the face itself: a step's own grade on a face of
    /// gradient g is g times the cosine of its angle to straight uphill, so a
    /// diagonal climbs a 63 degree face at 55 and zigzags up any face at all.
    /// The client's body cannot (it slides off ground steeper than its floor
    /// limit whichever way it faces), so neither may a modified client.
    ///
    /// Going up it: up a gentle slope to a cliff's edge the last step can end
    /// a hair past the edge and still higher than it began. That is no climb,
    /// and two shorter steps would have been taken. Refused, it was refused
    /// again in every tick after: one run in 37 off a cliff on the real zone
    /// stopped at the edge, a mob's for good, and a player's with their own
    /// screen showing them over it (2026-12-23).
    pub fn slope_ok(&self, from: Vec3f, to: Vec3f) -> bool {
        if !(from.x.is_finite() && from.z.is_finite() && to.x.is_finite() && to.z.is_finite()) {
            return false;
        }
        let rise = self.ground(to.x, to.z) - self.ground(from.x, from.z);
        if rise <= 0.0 {
            return true;
        }
        let limit = slope_limit_tan() * (1.0 + SLOPE_SLACK);
        let run = ((to.x - from.x).powi(2) + (to.z - from.z).powi(2)).sqrt();
        if rise > run * limit {
            return false;
        }
        !self.up_a_face(to.x, to.z, (to.x - from.x, to.z - from.z))
    }

    /// Whether the ground at (x, z) is too steep to climb and a step that goes
    /// `along` goes up it there.
    fn up_a_face(&self, x: f32, z: f32, along: (f32, f32)) -> bool {
        let (gx, gz) = self.gradient(x, z);
        let limit = slope_limit_tan() * (1.0 + SLOPE_SLACK);
        gx * along.0 + gz * along.1 > 0.0 && (gx * gx + gz * gz).sqrt() > limit
    }

    /// Whether a body on the bare ground at `from` could walk to `to`: the
    /// straight line between them, in pieces no longer than `WALK_PIECE`, each a
    /// step `slope_ok` takes (downhill always, never up onto a face). Solids are
    /// not asked: what asks is `Obstacles::place`, putting a body out of one, and
    /// what it must not do is put the body somewhere its feet could not have
    /// taken it, such as the top of the cliff at the mountains' foot (the
    /// measurement of 2026-12-10: 41 of 237,947 bodies put inside a solid on
    /// walkable ground were set on the mountains, 30 m or more up). Not finite:
    /// never.
    pub fn walks_to(&self, from: P2, to: P2) -> bool {
        if !(from.x.is_finite() && from.z.is_finite() && to.x.is_finite() && to.z.is_finite()) {
            return false;
        }
        let len = from.dist_to(to);
        let pieces = ((len / WALK_PIECE).ceil() as usize).max(1);
        let at = |k: usize| {
            let s = k as f32 / pieces as f32;
            Vec3f {
                x: from.x + (to.x - from.x) * s,
                y: 0.0,
                z: from.z + (to.z - from.z) * s,
            }
        };
        (0..pieces).all(|k| self.slope_ok(at(k), at(k + 1)))
    }

    /// Whether a land creature on foot at `from`, walking straight at `goal`,
    /// comes to anywhere within `reach` of it that it can stand: in pieces no
    /// longer than `REACH_PIECE`, each onto its footing there (a stair is
    /// climbed, a bridge walked over). Solids in the way are not asked about,
    /// a walker goes round those; but where it ends it needs room, and there
    /// is none inside the crate its goal stands on.
    ///
    /// With `heed_ground` a piece that goes up a face (`foot_piece_ok`) or into
    /// swimming depth ends the walk. Without, it goes on over both, and only
    /// the place it ends at has to be dry.
    ///
    /// What asks is a mob that has been held, of the target it is after
    /// (`Entity::cut_off_from`). Not finite: never.
    pub fn walk_reaches(&self, from: Vec3f, goal: Vec3f, reach: f32, heed_ground: bool) -> bool {
        let len = from.xz_distance_to(goal);
        if !(len.is_finite() && from.y.is_finite() && goal.y.is_finite()) {
            return false;
        }
        let pieces = ((len / REACH_PIECE).ceil() as usize).max(1);
        // Asked once for the whole walk: most have no water near them.
        let wet = self.waters.near(
            (from.x + goal.x) * 0.5,
            (from.z + goal.z) * 0.5,
            len * 0.5 + REACH_PIECE,
        );
        let (mut at, mut dry) = (from, true);
        for k in 0..=pieces {
            if dry
                && at.distance_to(goal) <= reach
                && self
                    .obstacles
                    .is_free_at(P2::of(at), BODY_RADIUS, Span::on_foot(at.y))
            {
                return true;
            }
            if k == pieces {
                break;
            }
            let s = (k + 1) as f32 / pieces as f32;
            let to = Vec3f {
                x: from.x + (goal.x - from.x) * s,
                y: at.y,
                z: from.z + (goal.z - from.z) * s,
            };
            let (footed, deep) = self.walk_piece(at, to, wet);
            if heed_ground && (deep || !self.foot_piece_ok(at, to, wet)) {
                return false;
            }
            (at, dry) = (footed, !deep);
        }
        false
    }

    /// One piece of such a walk, from its feet `at` to `to`: its footing there,
    /// and whether that is in swimming depth (`wet`: there is water near the
    /// walk at all).
    fn walk_piece(&self, at: Vec3f, to: Vec3f, wet: bool) -> (Vec3f, bool) {
        let footed = self.footing(at, to);
        let deep = wet
            && self.float_height(to.x, to.z).is_some_and(|float| {
                let on_a_top = self.deck_at(footed.x, footed.z, footed.y).is_some();
                !(on_a_top && footed.y > float)
            });
        (footed, deep)
    }

    /// `foot_step_ok` for one piece of a walk, which is longer than the steps
    /// it stands for: on the bare ground nothing between its two ends may
    /// stop them either (`held_between`).
    fn foot_piece_ok(&self, from: Vec3f, to: Vec3f, wet: bool) -> bool {
        if self.top_within_step(from, to.x, to.z).is_some()
            || self.deck_at(from.x, from.z, from.y).is_some()
        {
            return self.foot_step_ok(from, to);
        }
        self.slope_ok(from, to) && !self.held_between(from, to, wet)
    }

    /// Whether the ground between `from` and `to`, less than a cell apart,
    /// would stop a body that walks there in the shortest of steps: a face it
    /// would go up, or swimming depth (`wet`: there is water near). A straight
    /// line can clip the corner of a facet no wider there than a hand. A piece
    /// of a walk went over it that every mob was stopped by, so one that stood
    /// rooted or stunned on such a line was open to people it could not get to
    /// (the keep-away soak, 2026-12-23).
    fn held_between(&self, from: Vec3f, to: Vec3f, wet: bool) -> bool {
        let (ax, az) = self.local(from.x, from.z);
        let (bx, bz) = self.local(to.x, to.z);
        let cell = self.cell_size;
        // Where it goes from one triangle into the next: over an edge that
        // runs along z, one along x, a diagonal. No more than one of each.
        let over = |a: f32, b: f32| {
            let (ka, kb) = ((a / cell).floor(), (b / cell).floor());
            if ka == kb {
                1.0
            } else {
                ((ka.max(kb) * cell - a) / (b - a)).clamp(0.0, 1.0)
            }
        };
        let mut edges = [over(ax, bx), over(az, bz), over(ax + az, bx + bz)];
        if edges.iter().all(|&t| t >= 1.0) {
            // One triangle, a plane: its two ends say it all.
            return false;
        }
        edges.sort_by(f32::total_cmp);
        let (dx, dz) = (to.x - from.x, to.z - from.z);
        let at = |t: f32| (from.x + dx * t, from.z + dz * t);
        let mut begins = 0.0;
        for ends in edges.into_iter().chain([1.0]) {
            if ends > begins {
                let (x, z) = at((begins + ends) * 0.5);
                if self.up_a_face(x, z, (dx, dz)) {
                    return true;
                }
            }
            let (x, z) = at(ends);
            if wet && ends < 1.0 && self.float_height(x, z).is_some() {
                return true;
            }
            begins = ends;
        }
        false
    }

    /// The slope of the ground under a point, as (dh/dx, dh/dz): the plane of
    /// the triangle there; flat where the ground is the floor (past the mesh,
    /// or where the mesh dips under the floor) and for a non-finite point.
    pub fn gradient(&self, x: f32, z: f32) -> (f32, f32) {
        let (lx, lz) = self.local(x, z);
        let Some(c) = self.cell(lx, lz) else {
            return (0.0, 0.0);
        };
        let Some(h) = self.mesh_height_local(lx, lz) else {
            return (0.0, 0.0);
        };
        if h < self.floor_y {
            return (0.0, 0.0);
        }
        let (dx, dz) = if c.lower() {
            (c.h10 - c.h00, c.h01 - c.h00)
        } else {
            (c.h11 - c.h01, c.h11 - c.h10)
        };
        (dx / self.cell_size, dz / self.cell_size)
    }

    /// Move `(x, z)` down the ground's gradient until the ground there is at
    /// or below `y`, or until the ground is a floor (a gradient no steeper
    /// than `floor_tan`): a falling body that meets a face too steep to stand
    /// on slides down it, as the client's body slides off a wall, and lands
    /// on the first floor the slide reaches (`fall.rs`). Returns where the
    /// slide got to; a body still inside a face after the passes rests
    /// against it there.
    pub fn slide_clear(&self, x: f32, z: f32, y: f32, floor_tan: f32) -> (f32, f32) {
        let (mut x, mut z) = (x, z);
        // A face spans a cell or two; each pass clears the plane under the
        // point, and a crossing into the next cell gets another pass.
        for _ in 0..8 {
            let excess = self.ground(x, z) - y;
            if excess <= 0.0 {
                break;
            }
            let (gx, gz) = self.gradient(x, z);
            let g = (gx * gx + gz * gz).sqrt();
            if g <= floor_tan {
                break;
            }
            // Down the gradient the plane drops `g` a metre: a hair past the
            // distance that clears it.
            let d = excess / g * 1.001 + 1e-4;
            x -= d * gx / g;
            z -= d * gz / g;
        }
        (x, z)
    }

    /// One tick of a player's movement (`Step`): the horizontal step `(dx, dz)` from
    /// `from`, taken as the client's body takes it. Uphill the step shrinks
    /// exactly as `move_and_slide` shrinks it: the motion loses `sin²θ` of
    /// its part up the slope, so straight uphill it covers `cos²θ` of the
    /// flat distance (measured 2026-11-03 with the client's
    /// `tools/probe_ramp_speed.gd`: 3.75 m/s of 5 at 30°). Downhill and
    /// across it keeps its length, as the body does with its floor snap. A
    /// step whose rise breaks the slope rule is refused and the player stays.
    /// A step that would carry a body off the plate ends at its edge
    /// (`hold_to_plate`), under the same slope rule as any other; that is no
    /// refusal. The result stands on the ground, a zero step included, so a
    /// teleport or a load never leaves a player in the air.
    pub fn player_step(&self, from: Vec3f, dx: f32, dz: f32) -> Step {
        let here = self.ground_vec(from);
        if !(dx.is_finite() && dz.is_finite()) || (dx == 0.0 && dz == 0.0) {
            // Nothing to take (the Move handler already dropped a non-finite
            // direction): not a slope refusal.
            return Step::taken(here);
        }
        let (gx, gz) = self.gradient(from.x, from.z);
        let up = dx * gx + dz * gz;
        let (dx, dz) = if up > 0.0 {
            // tan²θ, then sin²θ; the unit direction of steepest ascent and
            // the step's part along it.
            let s2 = gx * gx + gz * gz;
            let sin2 = s2 / (1.0 + s2);
            let g = s2.sqrt();
            let (ux, uz) = (gx / g, gz / g);
            let along = dx * ux + dz * uz;
            (dx - sin2 * along * ux, dz - sin2 * along * uz)
        } else {
            (dx, dz)
        };
        let (x, z) = self.hold_to_plate(from, from.x + dx, from.z + dz);
        let to = Vec3f { x, y: here.y, z };
        if !self.slope_ok(here, to) {
            return Step {
                pos: here,
                refused: true,
            };
        }
        Step::taken(self.ground_vec(to))
    }

    /// One tick of a body's step on foot with the standable solids in it
    /// (docs/design/standing_on_scenery.md). On the ground, onto ground, the
    /// step is `player_step`'s. On a standable top, or onto one no more than
    /// `STEP_UP` over the feet, it is a flat step (a top is level) onto the
    /// footing there; one that would climb from a top onto ground more than
    /// `STEP_UP` over the feet, or onto a face, is refused as a face is. The
    /// plate's edge holds it either way. The result stands on its footing.
    pub fn foot_step(&self, from: Vec3f, dx: f32, dz: f32) -> Step {
        if !(dx.is_finite() && dz.is_finite()) {
            return Step::taken(self.body_footing(from, from));
        }
        let (x, z) = self.hold_to_plate(from, from.x + dx, from.z + dz);
        let on_top = self.on_a_top(from);
        let onto_top = self.top_within_step(from, x, z).is_some();
        if !(on_top || onto_top) {
            // Uphill the ground step is bent along the slope, so it can end
            // on a top the straight step missed: it stands on it there, as
            // the client's body does (the walk soak's find, 2026-12-10: a
            // slide along a hillside onto a block's edge kept the body 0.2 m
            // under the block's top).
            let step = self.player_step(from, dx, dz);
            return Step {
                pos: self.body_footing(from, step.pos),
                ..step
            };
        }
        let to = Vec3f { x, y: from.y, z };
        if !self.foot_step_ok(from, to) {
            return Step {
                pos: self.body_footing(from, from),
                refused: true,
            };
        }
        Step::taken(self.body_footing(from, to))
    }

    /// Whether a body on foot at `from` may stand at `to`'s XZ after a step:
    /// onto a standable top within `STEP_UP` of its feet, yes; off a top,
    /// onto ground no more than `STEP_UP` over its feet that is no face it
    /// goes up (or any ground lower than its feet); on the ground, the slope
    /// rule.
    pub fn foot_step_ok(&self, from: Vec3f, to: Vec3f) -> bool {
        if self.top_within_step(from, to.x, to.z).is_some() {
            return true;
        }
        if self.on_a_top(from) {
            let ground = self.ground(to.x, to.z);
            if !(ground.is_finite() && from.y.is_finite()) {
                return false;
            }
            if ground <= from.y {
                return true;
            }
            return ground - from.y <= STEP_UP
                && !self.up_a_face(to.x, to.z, (to.x - from.x, to.z - from.z));
        }
        self.slope_ok(from, to)
    }

    /// Whether a body on foot rising from `from` to `to` (both on their
    /// footing) would put its head into the underside of a solid it was
    /// walking under. A step up a slope or onto a top under a deck is not
    /// taken then: the span a step is judged by is the body's before the
    /// step, so the deck that cleared its head there would otherwise let the
    /// head into it, and a jump from there would not see it as a ceiling
    /// (the walk soak's find, 2026-12-10).
    pub fn head_meets_underside(&self, from: Vec3f, to: Vec3f) -> bool {
        to.y > from.y
            && self
                .obstacles
                .ceiling(P2::new(to.x, to.z), BODY_RADIUS, from.y + BODY_HEIGHT)
                .is_some_and(|underside| to.y + BODY_HEIGHT > underside)
    }

    /// How high a body at `at` that would rise to `want_y` comes: no higher than
    /// its head has room for under what hangs over it.
    pub fn rise_to(&self, at: Vec3f, want_y: f32) -> f32 {
        self.obstacles
            .ceiling(P2::of(at), BODY_RADIUS, at.y + BODY_HEIGHT)
            .map_or(want_y, |under| want_y.min((under - BODY_HEIGHT).max(at.y)))
    }

    /// `at`'s XZ on the footing a body on foot with its feet at `from.y`
    /// finds there (`support`, stepping up `STEP_UP`).
    pub fn footing(&self, from: Vec3f, at: Vec3f) -> Vec3f {
        Vec3f {
            x: at.x,
            y: self.support(at.x, at.z, from.y, STEP_UP),
            z: at.z,
        }
    }

    /// `footing` for a player's body: its width counted (`body_floor`), and a
    /// floor it rests on (`landing_floor`). A step takes its footing as a fall
    /// takes its landing.
    pub fn body_footing(&self, from: Vec3f, at: Vec3f) -> Vec3f {
        Vec3f {
            x: at.x,
            y: self.landing_floor(at.x, at.z, from.y, STEP_UP),
            z: at.z,
        }
    }

    /// The top of a standable solid over `(x, z)` that a body on foot at
    /// `from` steps onto (no more than `STEP_UP` over its feet, above the
    /// ground there).
    fn top_within_step(&self, from: Vec3f, x: f32, z: f32) -> Option<f32> {
        let top = self.obstacles.stand_top(P2::new(x, z), from.y + STEP_UP)?;
        (top > self.ground(x, z)).then_some(top)
    }

    /// Whether `a` and `b`, each raised by `LOS_HEIGHT`, see each other: over
    /// the terrain, and past everything that stands on it (a wall, a trunk, a
    /// rock, a crown: `Obstacles::sight_blocked`). Inside one triangle the ground is a plane and the sight
    /// line is a line, so their difference is linear there: the clearance is
    /// checked at both ends and wherever the line crosses a cell edge or a cell
    /// diagonal, and if it holds at all of those it holds between them (the
    /// floor keeps that true: the clearance over `max(mesh, floor)` is the
    /// smaller of two linear functions, lowest at an end). Exact for the
    /// client's collider, no step size, no thin ridge stepped over.
    pub fn can_see(&self, a: Vec3f, b: Vec3f) -> bool {
        let finite = |p: Vec3f| p.x.is_finite() && p.y.is_finite() && p.z.is_finite();
        if !(finite(a) && finite(b)) {
            return false;
        }
        let a = Vec3f {
            y: a.y + LOS_HEIGHT,
            ..a
        };
        let b = Vec3f {
            y: b.y + LOS_HEIGHT,
            ..b
        };
        self.min_clearance(a, b) >= -LOS_TOLERANCE && !self.obstacles.sight_blocked(a, b)
    }

    /// The lowest height of the segment `a` to `b` over the ground, found at
    /// the ends and at the crossings of every cell edge and cell diagonal
    /// (the only places a piecewise-linear difference can be lowest). Both
    /// ends finite.
    fn min_clearance(&self, a: Vec3f, b: Vec3f) -> f32 {
        let (ax, az) = self.local(a.x, a.z);
        let (bx, bz) = self.local(b.x, b.z);
        let mut ts: Vec<f32> = vec![0.0, 1.0];
        // The cell edges along x, along z, and the diagonals (lx + lz = k * cell).
        push_crossings(&mut ts, ax, bx, self.cell_size, self.grid_size);
        push_crossings(&mut ts, az, bz, self.cell_size, self.grid_size);
        push_crossings(
            &mut ts,
            ax + az,
            bx + bz,
            self.cell_size,
            2 * self.grid_size,
        );
        ts.into_iter()
            .map(|t| {
                let p = Vec3f {
                    x: a.x + (b.x - a.x) * t,
                    y: a.y + (b.y - a.y) * t,
                    z: a.z + (b.z - a.z) * t,
                };
                p.y - self.ground_snapped(p.x, p.z)
            })
            .fold(f32::INFINITY, f32::min)
    }
}

fn slope_limit_tan() -> f32 {
    SLOPE_LIMIT_DEG.to_radians().tan()
}

/// A point's cell: its fraction across the cell (`u` along x, `v` along z)
/// and the four corner heights, `h<x><z>`.
struct Cell {
    u: f32,
    v: f32,
    h00: f32,
    h10: f32,
    h01: f32,
    h11: f32,
}

impl Cell {
    /// On the lower triangle, the one with the (x0, z0) corner: the cell is
    /// split on the diagonal from (x1, z0) to (x0, z1), the client's own.
    fn lower(&self) -> bool {
        self.u + self.v <= 1.0
    }
}

/// The parameters in (0, 1) at which a coordinate moving from `s0` to `s1`
/// crosses the lines `k * cell` for `k` in `0..=kmax` (the grid's own lines;
/// past them the ground is the flat floor and needs no sample).
fn push_crossings(ts: &mut Vec<f32>, s0: f32, s1: f32, cell: f32, kmax: usize) {
    if s0 == s1 {
        return;
    }
    let (lo, hi) = if s0 < s1 { (s0, s1) } else { (s1, s0) };
    let k0 = ((lo / cell).ceil().max(0.0)) as usize;
    let k1 = (hi / cell).floor();
    if k1 < 0.0 {
        return;
    }
    let k1 = (k1 as usize).min(kmax);
    for k in k0..=k1 {
        let t = (k as f32 * cell - s0) / (s1 - s0);
        if t > 0.0 && t < 1.0 {
            ts.push(t);
        }
    }
}

/// The ground this binary was built with. Parsed once; a file that does not
/// parse or whose hash does not match stops the server at first use, which
/// `main` makes the boot line.
pub fn compiled() -> &'static Terrain {
    static TERRAIN: OnceLock<Terrain> = OnceLock::new();
    TERRAIN.get_or_init(|| {
        Terrain::parse(TERRAIN_TOML)
            .unwrap_or_else(|e| panic!("terrain.toml must be valid; fix the embedded file: {e}"))
            .with_waters(Arc::clone(super::water::compiled()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};

    fn at(x: f32, z: f32) -> Vec3f {
        Vec3f { x, y: 0.0, z }
    }

    /// A 4x4 grid of 2 m cells with pseudo-random heights in [0, 5).
    fn bumpy(seed: u64) -> Terrain {
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let heights = (0..25).map(|_| rng.gen_range(0.0..5.0)).collect();
        Terrain::from_heights(4, 2.0, [0.0; 3], -10.0, heights).unwrap()
    }

    /// The client's own triangle list for a terrain (`TerrainMesh._rebuild`),
    /// as (x, y, z) corners in world space.
    fn client_triangles(t: &Terrain) -> Vec<[Vec3f; 3]> {
        let gs = t.grid_size;
        let half = t.half();
        let corner = |ix: usize, iz: usize| Vec3f {
            x: t.origin.x - half + ix as f32 * t.cell_size,
            y: t.origin.y + t.vertex(ix, iz),
            z: t.origin.z - half + iz as f32 * t.cell_size,
        };
        let mut tris = Vec::new();
        for z in 0..gs {
            for x in 0..gs {
                tris.push([corner(x, z), corner(x, z + 1), corner(x + 1, z)]);
                tris.push([corner(x + 1, z), corner(x, z + 1), corner(x + 1, z + 1)]);
            }
        }
        tris
    }

    /// A vertical ray down at (x, z) against the triangle list: the height of
    /// the plane of whichever triangle contains the point in XZ, by its
    /// barycentric weights (each corner's weight is the area of the triangle
    /// the point makes with the other two, over the whole).
    fn ray_down(tris: &[[Vec3f; 3]], x: f32, z: f32) -> Option<f32> {
        let area = |ax: f32, az: f32, bx: f32, bz: f32, cx: f32, cz: f32| {
            (bx - ax) * (cz - az) - (cx - ax) * (bz - az)
        };
        for [p0, p1, p2] in tris {
            let d = area(p0.x, p0.z, p1.x, p1.z, p2.x, p2.z);
            if d.abs() < 1e-9 {
                continue;
            }
            let w0 = area(x, z, p1.x, p1.z, p2.x, p2.z) / d;
            let w1 = area(p0.x, p0.z, x, z, p2.x, p2.z) / d;
            let w2 = 1.0 - w0 - w1;
            let eps = -1e-5;
            if w0 >= eps && w1 >= eps && w2 >= eps {
                return Some(w0 * p0.y + w1 * p1.y + w2 * p2.y);
            }
        }
        None
    }

    #[test]
    fn every_vertex_returns_its_height() {
        let t = bumpy(1);
        for iz in 0..=4 {
            for ix in 0..=4 {
                let x = -4.0 + ix as f32 * 2.0;
                let z = -4.0 + iz as f32 * 2.0;
                let want = t.vertex(ix, iz);
                assert!((t.ground(x, z) - want).abs() < 1e-5, "vertex ({ix}, {iz})");
            }
        }
    }

    #[test]
    fn inside_each_triangle_is_the_plane_through_its_corners() {
        // One cell, corners h00 = 0, h10 = 4, h01 = 2, h11 = 10, on a 1x1 grid
        // of 2 m cells centred on the origin: local (0, 0) is world (-1, -1).
        let t = Terrain::from_heights(1, 2.0, [0.0; 3], -100.0, vec![0.0, 4.0, 2.0, 10.0]).unwrap();
        // Lower triangle, u = 0.25, v = 0.25: 0 + 0.25 * 4 + 0.25 * 2 = 1.5.
        assert!((t.ground(-0.5, -0.5) - 1.5).abs() < 1e-5);
        // Upper triangle, u = 0.75, v = 0.75: 10 + 0.25 * (2 - 10) + 0.25 * (4 - 10) = 6.5.
        assert!((t.ground(0.5, 0.5) - 6.5).abs() < 1e-5);
        // On the diagonal, u = 0.5, v = 0.5: both planes give 3.0.
        assert!((t.ground(0.0, 0.0) - 3.0).abs() < 1e-5);
        // Bilinear would give 4.0 there; the client's collider does not.
        assert!((t.ground(0.0, 0.0) - 4.0).abs() > 0.5);
    }

    #[test]
    fn a_ray_down_the_clients_triangles_agrees_everywhere() {
        for seed in 0..4u64 {
            let t = bumpy(seed);
            let tris = client_triangles(&t);
            let mut rng = rand::rngs::StdRng::seed_from_u64(100 + seed);
            for _ in 0..2000 {
                let x = rng.gen_range(-4.0..4.0f32);
                let z = rng.gen_range(-4.0..4.0f32);
                let want = ray_down(&tris, x, z).expect("inside the grid");
                let got = t.mesh_height(x, z).expect("inside the grid");
                assert!(
                    (got - want).abs() < 1e-4,
                    "seed {seed} at ({x}, {z}): {got} vs {want}"
                );
            }
        }
    }

    #[test]
    fn the_edges_and_corners_are_inside() {
        let t = bumpy(2);
        assert!(t.mesh_height(-4.0, -4.0).is_some());
        assert!(t.mesh_height(4.0, 4.0).is_some());
        assert!(t.mesh_height(4.0, -4.0).is_some());
        assert!(t.mesh_height(0.0, 4.0).is_some());
        assert!((t.mesh_height(4.0, 4.0).unwrap() - t.vertex(4, 4)).abs() < 1e-5);
    }

    #[test]
    fn outside_the_extent_is_the_floor() {
        let t = bumpy(3);
        assert_eq!(t.mesh_height(4.001, 0.0), None);
        assert_eq!(t.ground(4.001, 0.0), -10.0);
        assert_eq!(t.ground(-5.0, -5.0), -10.0);
        assert_eq!(t.ground(0.0, 1000.0), -10.0);
    }

    #[test]
    fn a_valley_below_the_floor_is_the_floor() {
        let t = Terrain::from_heights(1, 2.0, [0.0; 3], 0.0, vec![-3.0, -3.0, -3.0, -3.0]).unwrap();
        assert_eq!(t.ground(0.0, 0.0), 0.0);
        assert_eq!(t.mesh_height(0.0, 0.0), Some(-3.0));
    }

    #[test]
    fn a_non_finite_point_is_the_floor() {
        let t = bumpy(4);
        assert_eq!(t.ground(f32::NAN, 0.0), -10.0);
        assert_eq!(t.ground(0.0, f32::INFINITY), -10.0);
        assert_eq!(t.ground(f32::NEG_INFINITY, f32::NAN), -10.0);
    }

    #[test]
    fn the_origin_moves_the_grid() {
        let t = Terrain::from_heights(1, 2.0, [100.0, 5.0, -50.0], -100.0, vec![1.0; 4]).unwrap();
        assert!((t.ground(100.0, -50.0) - 6.0).abs() < 1e-5);
        assert_eq!(t.mesh_height(0.0, 0.0), None);
    }

    #[test]
    fn the_compiled_terrain_parses_and_its_hash_matches() {
        let t = compiled();
        assert_eq!(t.grid_size(), 400);
        assert_eq!(t.cell_size(), 10.0);
        // The valley (the client's docs/design/valley.md): it climbs from the
        // quay in the south-west to the House of Names in the north-east,
        // the harbour town stands on its level terrace, and mountains well
        // over the valley's own ground close it everywhere but on the bay.
        let arrival = crate::world::STARTER_SPAWN;
        assert_eq!(t.ground(arrival.x, arrival.z), arrival.y);
        let gate = t.ground(1100.0, -1252.0);
        assert!(
            (150.0..200.0).contains(&gate),
            "the portal's rise stands at {gate}"
        );
        let halfway = t.ground(-170.0, -10.0);
        assert!(
            halfway > 15.0 && halfway < 25.0,
            "the Coldrun's bed by The Sounding: {halfway}"
        );
        for (x, z) in [
            (-2000.0, -1000.0),
            (2000.0, 0.0),
            (0.0, -2000.0),
            (600.0, 2000.0),
            (2000.0, 2000.0),
            (2000.0, -2000.0),
        ] {
            let h = t
                .mesh_height(x, z)
                .expect("the plate's edge is on the mesh");
            assert!(h >= 160.0, "({x}, {z}): {h}");
        }
    }

    #[test]
    fn a_hand_edited_file_is_refused() {
        let text = TERRAIN_TOML.replacen("0.0,", "1.5,", 1);
        assert_ne!(text, TERRAIN_TOML, "the fixture must change a height");
        let err = Terrain::parse(&text).expect_err("a changed height with the old hash");
        assert!(err.contains("hash"), "{err}");
        let wrong_count = TERRAIN_TOML.replacen("0.0,", "", 1);
        assert!(Terrain::parse(&wrong_count).is_err());
    }

    #[test]
    fn the_hash_is_the_sha256_of_the_canonical_bytes() {
        // A 1x1 grid of 2 m cells at the origin, flat at 0: the u32 1, the
        // float 2.0, then eight zero floats.
        let t = Terrain::flat(1, 2.0, 0.0);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&2.0f32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 32]);
        let want: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(t.hash_hex(), want);
        assert_eq!(t.hash_hex().len(), 64);
        // The exporter writes the same bytes: proven by the compiled file's
        // hash matching (`the_compiled_terrain_parses_and_its_hash_matches`).
    }

    // Slopes: a 1x1 grid of 20 m cells, the far edge raised to make a ramp.
    fn ramp(rise: f32) -> Terrain {
        Terrain::from_heights(1, 20.0, [0.0; 3], -100.0, vec![0.0, rise, 0.0, rise]).unwrap()
    }

    #[test]
    fn a_step_under_the_slope_limit_is_taken_and_one_over_it_refused() {
        let run = 0.25;
        let taken = ramp(20.0 * 59f32.to_radians().tan());
        assert!(taken.slope_ok(at(0.0, 0.0), at(run, 0.0)));
        let refused = ramp(20.0 * 61f32.to_radians().tan());
        assert!(!refused.slope_ok(at(0.0, 0.0), at(run, 0.0)));
        // The same faces, downhill: always allowed.
        assert!(refused.slope_ok(at(run, 0.0), at(0.0, 0.0)));
        // Across the slope: no rise, allowed.
        assert!(refused.slope_ok(at(0.0, 0.0), at(0.0, run)));
    }

    #[test]
    fn a_steep_face_is_refused_at_every_speed() {
        let cliff = ramp(20.0 * 70f32.to_radians().tan());
        for run in [0.000_025, 0.001, 0.01, 0.25, 0.41, 2.0, 10.0] {
            assert!(!cliff.slope_ok(at(0.0, 0.0), at(run, 0.0)), "run {run}");
        }
        // The client's own limit, 55°, at full speed: taken, with room.
        let steep_but_fair = ramp(20.0 * 55f32.to_radians().tan());
        assert!(steep_but_fair.slope_ok(at(0.0, 0.0), at(0.41, 0.0)));
    }

    /// The review's find (2026-11-04): a fixed allowance per step let a forged
    /// client climb any face with steps too short to measure. Ten thousand
    /// micro-steps (a direction of length 1e-4, 25 µm each) up a 70° face go
    /// nowhere.
    #[test]
    fn micro_steps_climb_no_face() {
        let cliff = ramp(20.0 * 70f32.to_radians().tan());
        let start = cliff.ground_vec(at(0.0, 0.0));
        let mut p = start;
        for _ in 0..10_000 {
            let step = cliff.player_step(p, 0.000_025, 0.0);
            assert!(step.refused, "every micro-step is a refusal: {step:?}");
            p = step.pos;
        }
        assert_eq!((p.x, p.y, p.z), (start.x, start.y, start.z), "{p:?}");
    }

    /// The last step up a gentle slope may end past a cliff's edge, higher
    /// than it began: it is taken, as the two shorter ones it stands for are.
    /// Nothing that goes up the cliff is.
    #[test]
    fn a_step_over_a_crest_is_no_climb() {
        // Up a gentle slope to x = 0, and down a cliff from there.
        let heights = (0..5).flat_map(|_| [2.0f32, 3.0, 4.0, 0.0, -4.0]).collect();
        let t = Terrain::from_heights(4, 2.0, [0.0; 3], -10.0, heights).unwrap();
        let limit = slope_limit_tan();
        assert!(t.gradient(1.0, 0.1).0 < -limit, "the cliff is a face");
        for step in [0.05f32, 0.1, 0.225, 0.3] {
            // (Of a step that crosses the crest, so much of it is before it.)
            for before in [0.1f32, 0.5, 0.85, 0.95, 0.99] {
                let from = t.ground_vec(at(-step * before, 0.1));
                let to = t.ground_vec(at(step * (1.0 - before), 0.1));
                assert!(t.slope_ok(from, to), "{step} m, {before} of it before");
                // And back up over it is a climb, however little of it: the
                // face's own foot is not the crest's.
                if before < 0.5 {
                    assert!(!t.slope_ok(to, t.ground_vec(at(to.x - 0.01, 0.1))));
                }
            }
        }
        // On the face itself nothing that gains height is taken, straight up
        // or aslant.
        let on = t.ground_vec(at(1.0, 0.1));
        for k in 0..64 {
            let (sin, cos) = (k as f32 / 64.0 * std::f32::consts::TAU).sin_cos();
            let to = t.ground_vec(at(on.x + 0.1 * cos, on.z + 0.1 * sin));
            assert_eq!(t.slope_ok(on, to), to.y <= on.y, "{k}: {} m", to.y - on.y);
        }
    }

    /// A step at an angle to straight uphill climbs a face at less than the
    /// face's own slope: on this 63 degree face a 45 degree diagonal climbs
    /// at 55, and the slope rule judged the step alone. A walker zigzagging
    /// from the flat ground at its foot never gets onto it.
    #[test]
    fn a_diagonal_climbs_no_face() {
        // Two 10 m cells along x: flat from x = -10 to 0, then a face rising
        // 20 m over the cell from x = 0 to 10 (63.4 degrees).
        let face = Terrain::from_heights(
            2,
            10.0,
            [0.0; 3],
            -100.0,
            vec![0.0, 0.0, 20.0, 0.0, 0.0, 20.0, 0.0, 0.0, 20.0],
        )
        .unwrap();
        let on_face = face.ground_vec(at(5.0, 0.0));
        let d = 0.25 / 2f32.sqrt();
        let diagonal = Vec3f {
            x: on_face.x + d,
            y: on_face.y,
            z: on_face.z + d,
        };
        assert!(
            !face.slope_ok(on_face, diagonal),
            "a 45 degree diagonal up the face"
        );
        // Along the face's contour: no rise, still a step (the body then
        // leaves the ground it cannot stand on, fall.rs).
        assert!(face.slope_ok(on_face, at(5.0, 0.25)));
        // Down it: always.
        assert!(face.slope_ok(on_face, at(4.75, 0.0)));
        let mut p = face.ground_vec(at(-2.0, -9.0));
        for i in 0..200 {
            // Zigzag: +x and +z, then +x and -z.
            let dz = if (i / 20) % 2 == 0 { d } else { -d };
            p = face.player_step(p, d, dz).pos;
            assert!(p.y < 0.01, "step {i}: the walker is {p:?}, up the face");
        }
    }

    /// A walk in pieces says what the steps of a mob would, whatever facet the
    /// line clips on its way and however narrowly: where it says the ground
    /// lets a body through, no march in steps of a centimetre is refused.
    #[test]
    fn a_walk_goes_over_no_facet_that_would_stop_a_step() {
        use rand::{rngs::StdRng, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(20261223);
        let (mut through, mut stopped, mut narrow) = (0u32, 0u32, 0u32);
        for seed in 0..40 {
            let t = bumpy(seed);
            let (min_x, min_z) = t.min_corner();
            let extent = t.grid_size() as f32 * t.cell_size();
            for _ in 0..150 {
                let mut spot = || {
                    let x = min_x + rng.gen_range(0.02..0.98f32) * extent;
                    let z = min_z + rng.gen_range(0.02..0.98f32) * extent;
                    t.ground_vec(at(x, z))
                };
                let (from, goal) = (spot(), spot());
                let len = from.xz_distance_to(goal);
                let walks = t.walk_reaches(from, goal, 0.01, true);
                let steps = (len / 0.01).ceil() as usize;
                let on = |k: usize| {
                    let s = k as f32 / steps as f32;
                    at(
                        from.x + (goal.x - from.x) * s,
                        from.z + (goal.z - from.z) * s,
                    )
                };
                let marches = (0..steps).all(|k| t.slope_ok(on(k), on(k + 1)));
                assert!(
                    marches || !walks,
                    "a march from {from:?} to {goal:?} on {seed} is refused and the walk is not"
                );
                through += u32::from(walks);
                stopped += u32::from(!walks);
                // (A facet a march of centimetres steps over.)
                narrow += u32::from(marches && !walks);
            }
        }
        assert!(through > 300 && stopped > 300, "{through}, {stopped}");
        assert!(narrow * 100 < through, "{narrow} of {through}");
    }

    /// Nor through any water a mob would have to swim in, however little of it
    /// there is on the line: on lines along the grid as well, where a piece ends
    /// just where one facet goes over into the next.
    #[test]
    fn a_walk_goes_through_no_pool_that_would_stop_a_step() {
        use rand::{rngs::StdRng, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(20261223);
        let (mut through, mut stopped, mut along_the_grid) = (0u32, 0u32, 0u32);
        for seed in 0..40 {
            // No face anywhere, and deep water in the hollows.
            let mut hills = StdRng::seed_from_u64(seed);
            let heights = (0..25).map(|_| hills.gen_range(0.0..2.4)).collect();
            let pools = crate::world::water::Waters::new(vec![crate::world::water::Water {
                name: "the pools".into(),
                center: [0.0, 0.0],
                level: 0.8 + crate::world::water::FLOAT_DRAFT,
                radius: 6.0,
            }]);
            let t = Terrain::from_heights(4, 2.0, [0.0; 3], -10.0, heights)
                .unwrap()
                .with_waters(Arc::new(pools.unwrap()));
            for i in 0..200 {
                let (from, goal) = if i % 2 == 0 {
                    let mut on = || rng.gen_range(-3.9..3.9f32);
                    (at(on(), on()), at(on(), on()))
                } else {
                    // Along a row of the grid's corners, or a column.
                    let mut corner = || 2.0 * rng.gen_range(-2..=2i32) as f32;
                    let (row, a, b) = (corner(), corner(), corner());
                    if i % 4 == 1 {
                        (at(a, row), at(b, row))
                    } else {
                        (at(row, a), at(row, b))
                    }
                };
                let (from, goal) = (t.ground_vec(from), t.ground_vec(goal));
                let deep = |p: Vec3f| t.float_height(p.x, p.z).is_some();
                if deep(from) || from.xz_distance_to(goal) < 0.5 {
                    continue;
                }
                let walks = t.walk_reaches(from, goal, 0.01, true);
                let steps = (from.xz_distance_to(goal) / 0.01).ceil() as usize;
                let wades = (0..=steps).all(|k| {
                    let s = k as f32 / steps as f32;
                    !deep(at(
                        from.x + (goal.x - from.x) * s,
                        from.z + (goal.z - from.z) * s,
                    ))
                });
                assert!(
                    wades || !walks,
                    "a march from {from:?} to {goal:?} on {seed} is in deep water, not the walk"
                );
                through += u32::from(walks);
                stopped += u32::from(!walks);
                along_the_grid += u32::from(!walks && i % 2 == 1);
            }
        }
        assert!(through > 300 && stopped > 300, "{through}, {stopped}");
        assert!(along_the_grid > 100, "{along_the_grid}");
    }

    #[test]
    fn the_gradient_is_the_triangles_slope_and_flat_off_the_mesh() {
        // Rising 10 m over the 20 m cell along +x.
        let t = ramp(10.0);
        let (gx, gz) = t.gradient(1.0, 1.0);
        assert!((gx - 0.5).abs() < 1e-6 && gz.abs() < 1e-6, "{gx} {gz}");
        assert_eq!(t.gradient(100.0, 0.0), (0.0, 0.0));
        assert_eq!(t.gradient(f32::NAN, 0.0), (0.0, 0.0));
        // Where the mesh is under the floor, the ground is the flat floor.
        let valley =
            Terrain::from_heights(1, 2.0, [0.0; 3], 0.0, vec![-3.0, -1.0, -3.0, -1.0]).unwrap();
        assert_eq!(valley.gradient(0.0, 0.0), (0.0, 0.0));
    }

    #[test]
    fn a_step_up_a_slope_covers_cos_squared_of_the_flat_distance() {
        // The 30° ramp rising along +x: the client's measured 3.75 m/s of 5.
        let t = ramp(20.0 * 30f32.to_radians().tan());
        let from = t.ground_vec(at(2.0, 1.0));
        let step = t.player_step(from, 0.25, 0.0);
        assert!(!step.refused, "a 30° slope is climbable: {step:?}");
        let to = step.pos;
        assert!((to.x - from.x - 0.25 * 0.75).abs() < 1e-4, "{to:?}");
        assert!((to.z - from.z).abs() < 1e-6);
        assert!((to.y - t.ground(to.x, to.z)).abs() < 1e-5);
        assert!(to.y > from.y);
        // Across the slope and downhill: the full step.
        let across = t.player_step(from, 0.0, 0.25).pos;
        assert!((across.z - from.z - 0.25).abs() < 1e-5);
        let down = t.player_step(t.ground_vec(at(5.0, 1.0)), -0.25, 0.0).pos;
        assert!((down.x - 4.75).abs() < 1e-5, "{down:?}");
        // Diagonally: only the part up the slope shrinks.
        let diag = t.player_step(from, 0.2, 0.2).pos;
        assert!((diag.x - from.x - 0.2 * 0.75).abs() < 1e-4, "{diag:?}");
        assert!((diag.z - from.z - 0.2).abs() < 1e-5);
    }

    #[test]
    fn a_falling_body_slides_clear_of_a_face_and_not_of_flat_ground() {
        // A 70° face rising along +x from x = -10 (0 m) to 10 (55 m): at x = 0
        // the ground is 27.5 m. A body at 20 m there is inside the face and
        // slides down-gradient (west) to where the face is at 20 m,
        // x = 20 / tan(70°) - 10 = -2.72.
        let t55 = 55f32.to_radians().tan();
        let cliff = ramp(20.0 * 70f32.to_radians().tan());
        let (x, z) = cliff.slide_clear(0.0, 0.0, 20.0, t55);
        assert!((x + 2.72).abs() < 0.02 && z.abs() < 1e-6, "({x}, {z})");
        assert!(cliff.ground(x, z) <= 20.0);
        // Already clear: unmoved.
        assert_eq!(cliff.slide_clear(-8.0, 0.0, 20.0, t55), (-8.0, 0.0));
        // Flat ground above the point is a floor: the slide stops there (the
        // body lands on it) rather than sliding anywhere.
        assert_eq!(compiled().slide_clear(3.0, 4.0, -1.0, t55), (3.0, 4.0));
        // A face with a floor at its foot: a body under the floor's level
        // slides down the face and stops on the floor, where it lands.
        let foot = Terrain::from_heights(
            2,
            10.0,
            [0.0; 3],
            0.0,
            vec![0.0, 0.0, 30.0, 0.0, 0.0, 30.0, 0.0, 0.0, 30.0],
        )
        .unwrap();
        let (x, z) = foot.slide_clear(5.0, 0.0, -1.0, t55);
        assert!(x < 0.0 && x > -1.0 && z.abs() < 1e-6, "({x}, {z})");
        assert_eq!(foot.gradient(x, z), (0.0, 0.0));
    }

    #[test]
    fn a_step_into_a_steep_face_is_refused_and_a_zero_step_still_pins() {
        let cliff = ramp(20.0 * 70f32.to_radians().tan());
        let from = cliff.ground_vec(at(1.0, 0.0));
        let stayed = cliff.player_step(from, 0.25, 0.0);
        assert!(stayed.refused, "{stayed:?}");
        assert_eq!((stayed.pos.x, stayed.pos.z), (from.x, from.z));
        let t = compiled();
        // A non-finite step is dropped, not refused: the handler never lets
        // one this far, and the counter is for the slope rule alone.
        let market = crate::world::STARTER_SPAWN;
        let p = t.player_step(at(market.x, market.z), f32::NAN, 0.0);
        assert!(!p.refused, "{p:?}");
        assert_eq!((p.pos.x, p.pos.y, p.pos.z), (market.x, market.y, market.z));
        let floating = Vec3f {
            y: market.y + 9.0,
            ..market
        };
        let pinned = t.player_step(floating, 0.0, 0.0);
        assert!(!pinned.refused);
        assert_eq!(pinned.pos.y, market.y);
    }

    /// A plate 10 m square at the origin, 5 m over the floor: what the zone's
    /// mountains are at the plate's edge, with the floor past them.
    fn raised_plate() -> Terrain {
        Terrain::from_heights(2, 5.0, [0.0; 3], 0.0, vec![5.0; 9]).unwrap()
    }

    /// The find of 2026-11-30: only a flier was held to the plate. A step past
    /// the mesh's edge was an ordinary step downhill (the ground there is the
    /// floor), so a body on the edge mountains walked off the map and fell
    /// their whole height.
    #[test]
    fn a_step_off_the_plate_ends_at_its_edge() {
        let t = raised_plate();
        // Toward the edge at x = 5: the step is cut there, on the mesh.
        let held = t.player_step(t.ground_vec(at(4.9, 0.0)), 0.25, 0.0);
        assert!(!held.refused, "held at the edge is no refusal: {held:?}");
        assert_eq!((held.pos.x, held.pos.y, held.pos.z), (5.0, 5.0, 0.0));
        // At the edge, straight out: nowhere to go, and still no refusal.
        let stays = t.player_step(held.pos, 0.25, 0.0);
        assert!(!stays.refused, "{stays:?}");
        assert_eq!((stays.pos.x, stays.pos.y, stays.pos.z), (5.0, 5.0, 0.0));
        // At an angle: what is left of the step runs along the edge.
        let along = t.player_step(held.pos, 0.2, 0.2).pos;
        assert_eq!((along.x, along.y), (5.0, 5.0));
        assert!((along.z - 0.2).abs() < 1e-6, "{along:?}");
        // A corner holds both ways.
        let corner = t.player_step(t.ground_vec(at(4.9, 4.9)), 0.3, 0.3).pos;
        assert_eq!((corner.x, corner.y, corner.z), (5.0, 5.0, 5.0));
        // And back in is an ordinary step.
        let back = t.player_step(held.pos, -0.25, 0.0).pos;
        assert_eq!((back.x, back.y, back.z), (4.75, 5.0, 0.0));
    }

    /// The edge holds from the inside only. A body already off the plate walks
    /// as it always did (the test grounds are patches in an endless floor and
    /// bodies stand beside them), walks onto the plate freely, and is held
    /// from then on. Nothing is ever moved onto the plate by the hold.
    #[test]
    fn the_plates_edge_holds_from_the_inside_only() {
        let t = Terrain::flat(2, 5.0, 0.0);
        assert!(t.on_plate(5.0, -5.0) && t.on_plate(0.0, 0.0));
        assert!(!t.on_plate(5.001, 0.0) && !t.on_plate(0.0, -5.001));
        assert!(!t.on_plate(f32::NAN, 0.0) && !t.on_plate(0.0, f32::INFINITY));
        let (on, outside) = (at(4.0, 0.0), at(8.0, 0.0));
        assert!(!t.leaves_plate(outside, 9.0, 0.0), "it was never on it");
        assert!(!t.leaves_plate(on, 4.5, 0.0));
        assert!(t.leaves_plate(on, 5.5, 0.0));
        assert_eq!(t.hold_to_plate(on, 3.0, 1.0), (3.0, 1.0));
        assert_eq!(t.hold_to_plate(on, 9.0, -9.0), (5.0, -5.0));
        assert_eq!(t.hold_to_plate(outside, 9.0, 0.0), (9.0, 0.0));
        // A target that is not finite holds the body where it is (flight's
        // clamp would send it to the plate's middle).
        assert_eq!(t.hold_to_plate(on, f32::NAN, 0.0), (4.0, 0.0));
        assert_eq!(t.hold_to_plate(on, 0.0, f32::INFINITY), (4.0, 0.0));
        // Outside, a step further out is taken whole; a step in crosses the
        // edge; and from the inside the next step out is held.
        assert_eq!(t.player_step(outside, 0.25, 0.0).pos.x, 8.25);
        let inside = t.player_step(at(5.1, 0.0), -0.25, 0.0).pos;
        assert!((inside.x - 4.85).abs() < 1e-5, "{inside:?}");
        assert_eq!(t.player_step(inside, 0.5, 0.0).pos.x, 5.0);
    }

    /// The held point must have the mesh under it: one rounding step past the
    /// edge and the ground there is the floor, which is the very fall the hold
    /// is there to prevent. Exact for the compiled ground and for the grounds
    /// the tests bring (their origins and sizes add up exactly); a ground that
    /// does not fails here before it reaches a server.
    #[test]
    fn the_plates_edge_is_on_the_mesh() {
        let own = [
            Terrain::flat(20, 20.0, 0.0),
            Terrain::from_heights(30, 5.0, [-90.0, 0.0, 100.0], 0.0, vec![0.0; 31 * 31]).unwrap(),
            Terrain::from_heights(8, 0.5, [-140.0, 0.0, 100.0], 0.0, vec![0.0; 81]).unwrap(),
            Terrain::from_heights(8, 2.0, [-140.0, 0.0, 100.0], 0.0, vec![0.0; 81]).unwrap(),
        ];
        for t in std::iter::once(compiled()).chain(own.iter()) {
            let half = t.half();
            let (min_x, min_z) = t.min_corner();
            let (mid_x, mid_z) = (min_x + half, min_z + half);
            for (sx, sz) in [
                (-1.0, -1.0),
                (-1.0, 0.0),
                (-1.0, 1.0),
                (0.0, -1.0),
                (0.0, 1.0),
                (1.0, -1.0),
                (1.0, 0.0),
                (1.0, 1.0),
            ] {
                let (x, z) = t.clamp_to_plate(mid_x + sx * 1.0e6, mid_z + sz * 1.0e6);
                assert!(
                    t.on_plate(x, z) && t.mesh_height(x, z).is_some(),
                    "{}: the edge toward ({sx}, {sz}) is held at ({x}, {z}), off the mesh",
                    t.describe()
                );
                assert!(
                    (x - (mid_x + sx * half)).abs() < 1e-3
                        && (z - (mid_z + sz * half)).abs() < 1e-3,
                    "{}: held at ({x}, {z}), not at the edge",
                    t.describe()
                );
            }
        }
    }

    #[test]
    fn step_toward_steps_by_the_horizontal_delta() {
        let here = at(0.0, 0.0);
        let above = Vec3f {
            x: 0.0,
            y: 50.0,
            z: 1.0,
        };
        // Directly below its target it arrives; the old 3D rule never did.
        let p = here.step_toward(above, 2.0);
        assert_eq!((p.x, p.y, p.z), (0.0, 0.0, 1.0));
        // The step's length is horizontal, whatever the height difference.
        let far = Vec3f {
            x: 10.0,
            y: 50.0,
            z: 0.0,
        };
        let p = here.step_toward(far, 0.3);
        assert!((p.x - 0.3).abs() < 1e-6 && p.z == 0.0 && p.y == 0.0);
    }

    #[test]
    fn the_flat_world_allows_every_step_and_a_non_finite_one_none() {
        let t = Terrain::flat(20, 20.0, 0.0);
        assert!(t.slope_ok(at(0.0, 0.0), at(0.41, 0.0)));
        assert!(t.slope_ok(at(-199.0, 50.0), at(-199.4, 50.3)));
        assert!(!t.slope_ok(at(0.0, 0.0), at(f32::NAN, 0.0)));
        assert!(!t.slope_ok(at(f32::INFINITY, 0.0), at(0.0, 0.0)));
    }

    // Sight: a 3x1 strip would do, but a 4x4 grid of 10 m cells with a ridge
    // down the middle row of vertices (x index 2) keeps the geometry plain.
    fn ridge(height: f32) -> Terrain {
        let mut heights = vec![0.0; 25];
        for iz in 0..=4 {
            heights[iz * 5 + 2] = height;
        }
        Terrain::from_heights(4, 10.0, [0.0; 3], 0.0, heights).unwrap()
    }

    #[test]
    fn the_flat_world_sees_everywhere() {
        let t = Terrain::flat(20, 20.0, 0.0);
        assert!(t.can_see(at(-150.0, -150.0), at(150.0, 150.0)));
        assert!(t.can_see(at(0.0, 0.0), at(30.0, 0.0)));
        assert!(t.can_see(at(-250.0, 0.0), at(250.0, 0.0)));
    }

    #[test]
    fn a_ridge_between_two_points_blocks_and_lowered_does_not() {
        // Feet at x = -15 and x = 15, eyes at 1.2 m; the ridge at x = 0.
        let a = at(-15.0, 3.0);
        let b = at(15.0, -2.0);
        assert!(!ridge(4.0).can_see(a, b));
        assert!(ridge(1.0).can_see(a, b));
        // A ridge of exactly eye height over flat feet is grazed: inside the
        // tolerance, sight.
        assert!(ridge(LOS_HEIGHT).can_see(at(-15.0, 0.0), at(15.0, 0.0)));
        assert!(!ridge(LOS_HEIGHT + 0.05).can_see(at(-15.0, 0.0), at(15.0, 0.0)));
    }

    #[test]
    fn sight_is_symmetric() {
        let t = ridge(2.0);
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        for _ in 0..500 {
            let a = at(rng.gen_range(-20.0..20.0), rng.gen_range(-20.0..20.0));
            let b = at(rng.gen_range(-20.0..20.0), rng.gen_range(-20.0..20.0));
            let a = t.ground_vec(a);
            let b = t.ground_vec(b);
            assert_eq!(t.can_see(a, b), t.can_see(b, a), "{a:?} {b:?}");
        }
    }

    #[test]
    fn a_target_on_the_crest_is_seen_from_both_feet() {
        let t = ridge(6.0);
        let crest = t.ground_vec(at(0.0, 0.0));
        assert!((crest.y - 6.0).abs() < 1e-5);
        assert!(t.can_see(at(-15.0, 0.0), crest));
        assert!(t.can_see(at(15.0, 0.0), crest));
        assert!(!t.can_see(at(-15.0, 0.0), at(15.0, 0.0)));
    }

    /// What a straight walk comes to is somewhere to strike from: dry, with
    /// room to stand, within reach of the goal. A river ends one that heeds
    /// the ground, and is no more in the way than a road is where there is a
    /// bridge; and nowhere in swimming depth will do, whether it heeds the
    /// ground or not.
    #[test]
    fn a_walk_goes_over_a_bridge_and_ends_in_no_deep_water() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        // A river thirteen metres wide between two banks, its bed 2.5 m down.
        let heights = (0..=40)
            .flat_map(|_| (0..=40).map(|ix| if (ix - 20i32).abs() <= 6 { -2.5 } else { 0.0 }))
            .collect();
        let river = Terrain::from_heights(40, 1.0, [0.0; 3], -10.0, heights)
            .unwrap()
            .with_waters(Arc::new(
                crate::world::water::Waters::new(vec![crate::world::water::Water {
                    name: "the river".into(),
                    center: [0.0, 0.0],
                    level: -0.5,
                    radius: 30.0,
                }])
                .unwrap(),
            ));
        let mut deck = Prism::rect(-8.0, -1.5, 8.0, 1.5, -0.2, 0.2);
        deck.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let bridged = river
            .clone()
            .with_obstacles(Arc::new(Obstacles::from_prisms(&[deck]).unwrap()));
        let (from, across) = (at(-12.0, 0.0), at(12.0, 0.0));
        let reach = 1.8;
        assert!(!river.walk_reaches(from, across, reach, true), "through it");
        assert!(river.walk_reaches(from, across, reach, false));
        assert!(bridged.walk_reaches(from, across, reach, true), "over it");
        // A swimmer out in the middle, and one in by the bank.
        let afloat = |x: f32| Vec3f {
            x,
            y: river.float_height(x, 0.0).expect("deep enough to swim"),
            z: 0.0,
        };
        for heed_ground in [true, false] {
            assert!(!river.walk_reaches(from, afloat(0.0), reach, heed_ground));
            assert!(river.walk_reaches(from, afloat(-5.8), reach, heed_ground));
        }
    }

    #[test]
    fn a_non_finite_end_has_no_sight() {
        let t = compiled();
        assert!(!t.can_see(at(f32::NAN, 0.0), at(1.0, 0.0)));
        assert!(!t.can_see(
            at(0.0, 0.0),
            Vec3f {
                x: 1.0,
                y: f32::INFINITY,
                z: 0.0
            }
        ));
    }

    /// The proof that the edge-crossing shortcut is exact: along random
    /// segments over random ground, the lowest clearance the crossings find is
    /// never above what a 1 cm march finds (the march can only miss a kink,
    /// never find a lower point), and never more than the march's step times
    /// the steepest slope below it (what a kink between two samples can hide).
    #[test]
    fn a_brute_force_march_agrees_with_the_edge_crossings() {
        // Heights in [0, 5) on 2 m cells over a floor at -10: a ground slope
        // under 2.5 along an axis and 3.6 along a diagonal, a sight line under
        // 2; at the grid's edge the ground drops to the floor, so the lowest
        // clearance can sit right at the edge with the march's nearest sample
        // a whole step inside it. A 5 mm step at a combined 5.6 hides 2.8 cm;
        // 4 cm leaves margin.
        let step = 0.005;
        let hidden_by_a_step = 0.04;
        let mut exact_below_the_march = 0;
        for seed in 0..6u64 {
            let t = bumpy(seed);
            let mut rng = rand::rngs::StdRng::seed_from_u64(200 + seed);
            for _ in 0..600 {
                let a = t.ground_vec(at(rng.gen_range(-5.0..5.0), rng.gen_range(-5.0..5.0)));
                let b = t.ground_vec(at(rng.gen_range(-5.0..5.0), rng.gen_range(-5.0..5.0)));
                let ea = Vec3f {
                    y: a.y + LOS_HEIGHT,
                    ..a
                };
                let eb = Vec3f {
                    y: b.y + LOS_HEIGHT,
                    ..b
                };
                let len = a.distance_to(b).max(step);
                let steps = (len / step).ceil() as usize;
                let mut marched = f32::INFINITY;
                for i in 0..=steps {
                    let s = i as f32 / steps as f32;
                    let x = ea.x + (eb.x - ea.x) * s;
                    let z = ea.z + (eb.z - ea.z) * s;
                    let y = ea.y + (eb.y - ea.y) * s;
                    marched = marched.min(y - t.ground(x, z));
                }
                let exact = t.min_clearance(ea, eb);
                assert!(
                    exact <= marched + 1e-4,
                    "seed {seed}: {a:?} to {b:?}: the crossings found {exact}, the march found lower, {marched}"
                );
                assert!(
                    marched - exact <= hidden_by_a_step,
                    "seed {seed}: {a:?} to {b:?}: the crossings found {exact}, the march only {marched}"
                );
                if exact < marched - 1e-4 {
                    exact_below_the_march += 1;
                }
                // And the answer itself agrees wherever the line is not grazed.
                if (marched + LOS_TOLERANCE).abs() > hidden_by_a_step {
                    assert_eq!(t.can_see(a, b), marched >= -LOS_TOLERANCE, "{a:?} to {b:?}");
                }
            }
        }
        // Kinks between samples are expected on bumpy ground; none at all would
        // mean the march was too fine to be a check.
        assert!(exact_below_the_march > 0);
    }

    #[test]
    fn an_invalid_terrain_is_refused_with_a_reason() {
        assert!(Terrain::from_heights(0, 2.0, [0.0; 3], 0.0, vec![0.0]).is_err());
        assert!(Terrain::from_heights(1, 0.0, [0.0; 3], 0.0, vec![0.0; 4]).is_err());
        assert!(Terrain::from_heights(1, 2.0, [0.0; 3], 0.0, vec![0.0; 3]).is_err());
        assert!(
            Terrain::from_heights(1, 2.0, [0.0; 3], 0.0, vec![0.0, f32::NAN, 0.0, 0.0]).is_err()
        );
        assert!(Terrain::from_heights(1, 2.0, [0.0; 3], f32::NAN, vec![0.0; 4]).is_err());
    }

    /// The walk soak's find of 2026-12-10, on its own ground: a step up a
    /// hillside aimed just past a block's edge is bent along the slope onto
    /// the block, and the body stands on the block's top there (it was left
    /// 0.2 m under it, on the ground the block stands in).
    #[test]
    fn a_step_bent_onto_a_top_stands_on_it() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let heights = vec![
            17.0, 18.6, 17.0, 17.0, 21.8, 17.0, 21.0, 21.0, 21.0, 18.6, 17.0, 21.8, 17.0, 21.0,
            21.0, 21.0, 18.6, 17.0, 17.0, 21.8, 17.0, 21.8, 17.0, 21.0, 21.0,
        ];
        let mut block = Prism::rect(18.25, -23.0, 23.75, -17.0, -1.0, 21.8);
        block.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = Terrain::from_heights(4, 4.0, [12.0, 0.0, -20.0], 0.0, heights)
            .unwrap()
            .with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(&[block]).unwrap(),
            ));
        let from = Vec3f {
            x: 20.0,
            y: 21.610907,
            z: -16.94546,
        };
        let (dx, dz) = (0.115484945, -0.04783543);
        // Aimed off the block, at ground the body could walk on.
        assert!(from.z + dz > -17.0);
        let step = t.foot_step(from, dx, dz);
        assert!(!step.refused);
        assert!(
            step.pos.z < -17.0,
            "the slope did not bend the step onto the block"
        );
        assert_eq!(step.pos.y, 21.8, "not on the block's top: {:?}", step.pos);
    }

    /// The walk soak's second find of 2026-12-10: walking up a ramp under a
    /// deck, the step whose feet would put the head into the deck's
    /// underside is the one not taken. A step that keeps the head under it,
    /// a step down, and a deck already in the body's span (a column, not a
    /// ceiling) are not caught.
    #[test]
    fn a_step_up_under_a_deck_stops_before_the_head_meets_it() {
        use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        // Rising 0.5 m a metre along x, from 0 at x = -2.
        let row = [0.0, 1.0, 2.0];
        let heights: Vec<f32> = (0..3).flat_map(|_| row).collect();
        let mut deck = Prism::rect(-2.0, -2.0, 2.0, 2.0, 2.6, 2.9);
        deck.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        let t = Terrain::from_heights(2, 2.0, [0.0; 3], -10.0, heights)
            .unwrap()
            .with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(&[deck]).unwrap(),
            ));
        let on = |x: f32| t.ground_vec(at(x, 0.0));
        let from = on(-0.9);
        assert!((from.y - 0.55).abs() < 1e-4);
        // Its head under the deck, and still under it after a short step.
        assert!(!t.head_meets_underside(from, on(-0.82)));
        // A step up to where the head would be 5 cm into it.
        assert!(t.head_meets_underside(from, on(-0.7)));
        // Down, never.
        assert!(!t.head_meets_underside(on(-0.7), from));
        // A body whose span the deck is already in meets it as a column,
        // which the resolve handles; it is no ceiling to it.
        assert!(!t.head_meets_underside(on(-0.7), on(-0.6)));
    }

    /// Flat ground at 0 with these standable blocks on it: x from, x to, z from,
    /// z to, underside, top.
    fn with_blocks(blocks: &[[f32; 6]]) -> Terrain {
        use crate::world::obstacles::{Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
        let prisms: Vec<Prism> = blocks
            .iter()
            .map(|&[x0, x1, z0, z1, base, top]| Prism {
                flags: FLAG_WALK | FLAG_SIGHT | FLAG_STAND,
                ..Prism::rect(x0, z0, x1, z1, base, top)
            })
            .collect();
        Terrain::flat(4, 10.0, 0.0)
            .with_obstacles(Arc::new(Obstacles::from_prisms(&prisms).unwrap()))
    }

    /// The floor of a body: held up over a gap it does not fit in, whatever its
    /// own height over it, and not over one it fits in or a low step beside it.
    #[test]
    fn a_gap_a_body_does_not_fit_in_is_no_floor_for_it() {
        let gap = |width: f32, low: f32, high: f32| {
            with_blocks(&[
                [-2.0, 0.0, -2.0, 2.0, -1.0, low],
                [width, 5.0, -2.0, 2.0, -1.0, high],
            ])
        };
        let t = gap(0.5, 0.9, 0.9);
        for feet in [0.9, 1.7, 30.0] {
            assert_eq!(t.body_floor(0.25, 0.0, feet, 0.0), 0.9, "from {feet} m up");
        }
        // Under their tops already, what is over its feet holds nothing up.
        assert_eq!(t.body_floor(0.25, 0.0, 0.4, 0.0), 0.0);
        // 0.8 m wide it goes down, off whichever its rim is over by a push.
        assert_eq!(gap(0.81, 0.9, 0.9).body_floor(0.1, 0.0, 0.9, 0.0), 0.0);
        // Steps, no higher than one over the ground between them.
        assert_eq!(
            gap(0.5, 0.45, 0.45).body_floor(0.25, 0.0, 0.45, STEP_UP),
            0.0
        );
        // Between a low one and a high one it is as on the low one, whichever it
        // comes from: a step down off the high one, or a fall.
        for high in [0.9, 1.5] {
            let t = gap(0.5, 0.6, high);
            for feet in [0.6, high] {
                let floor = t.body_floor(0.25, 0.0, feet, STEP_UP);
                assert_eq!(floor, 0.6, "from {feet} by a high one of {high}");
            }
        }
        // And at the plate's edge, where the push would take it off the plate.
        let t = with_blocks(&[[17.0, 19.8, -2.0, 2.0, -1.0, 0.9]]);
        assert_eq!(t.body_floor(19.9, 0.0, 0.9, 0.0), 0.9);
        assert_eq!(t.body_floor(16.9, 0.0, 0.9, 0.0), 0.0);
    }

    /// The walk soak's find (2026-12-23): off a high top by a push there is room,
    /// until the body is down beside a lower one its rim was never over. It is
    /// held up on the high one, or it would be let down to where it does not fit.
    #[test]
    fn a_body_is_held_up_where_a_push_brings_it_against_a_lower_top() {
        let t = with_blocks(&[
            [-2.0, 0.0, -2.0, 2.0, -1.0, 1.5],
            [0.7, 5.0, -2.0, 2.0, -1.0, 0.6],
        ]);
        assert_eq!(t.body_floor(0.2, 0.0, 1.5, 0.0), 1.5);
        // With its middle over the low one it goes down to that.
        assert_eq!(t.body_floor(0.75, 0.0, 1.5, 0.0), 0.6);
    }

    /// The doors-shut proof's find (2026-12-23): a body on a stair's rail under a
    /// low ceiling, the next piece of the rail a little higher. There is no room
    /// over that one, but the body is under it already: beside the rail it comes
    /// down. (Held up by it, there was no way off the rail at all.)
    #[test]
    fn a_top_over_a_bodys_feet_holds_nothing_up_when_it_can_come_down_from_there() {
        let t = with_blocks(&[
            [0.0, 0.07, -2.0, 0.1, 0.0, 1.0],
            [0.0, 0.07, 0.1, 2.0, 0.0, 1.167],
            [-3.0, 3.0, -3.0, 3.0, 3.11, 3.3],
        ]);
        assert_eq!(t.body_floor(0.03, 0.0, 1.0, STEP_UP), 1.0);
        assert_eq!(t.body_floor(-0.25, 0.0, 1.0, STEP_UP), 0.0);
    }

    /// The walk fuzzer's find (2026-12-23): a body walking down a slope with its
    /// rim over a top it could step onto, a wall close on its other side. Where
    /// the top came to stand a hair more than a step over the ground (less than
    /// `OVER_SLACK` more), it was no wall to the body on its way down and one to
    /// the body standing there, which then had no room. It is held up on the top.
    #[test]
    fn a_top_a_hair_over_a_step_holds_up_a_body_that_has_no_room_beside_it() {
        use crate::world::obstacles::BODY_RADIUS;
        let hair = STEP_UP + 0.0003;
        let slot = with_blocks(&[
            [-2.0, 0.0, -2.0, 2.0, -1.0, hair],
            [0.7, 5.0, -2.0, 2.0, -1.0, 0.65],
        ]);
        // Its feet a centimetre over the ground, as a step down a slope leaves
        // them: there the top is within a step, and the body is free.
        let at = P2::new(0.3, 0.0);
        assert!(slot
            .obstacles()
            .is_free_at(at, BODY_RADIUS, Span::on_foot(0.01)));
        let floor = slot.body_floor(at.x, at.z, 0.01, STEP_UP);
        assert_eq!(floor, hair);
        let stands = |t: &Terrain, floor: f32| {
            t.obstacles()
                .room_at(at, BODY_RADIUS, Span::on_foot(floor))
                .is_some()
        };
        assert!(stands(&slot, floor));
        assert!(!stands(&slot, 0.0), "the slot is one it does not fit in");
        // With nothing on its other side a push makes it room: it comes down.
        let open = with_blocks(&[[-2.0, 0.0, -2.0, 2.0, -1.0, hair]]);
        assert_eq!(open.body_floor(at.x, at.z, 0.01, STEP_UP), 0.0);
        assert!(stands(&open, 0.0));
        // And a top no more than a step over the ground is in nobody's way.
        let step = with_blocks(&[
            [-2.0, 0.0, -2.0, 2.0, -1.0, STEP_UP],
            [0.7, 5.0, -2.0, 2.0, -1.0, 0.65],
        ]);
        assert_eq!(step.body_floor(at.x, at.z, 0.01, STEP_UP), 0.0);
        assert!(stands(&step, 0.0));
    }
}
