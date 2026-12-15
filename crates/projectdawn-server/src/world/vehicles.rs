//! Vehicles (the client repo's docs/design/vehicles.md, slice 1a): things
//! with seats that carry players. This module is the data and the pure
//! rules: the kinds table (`data/vehicles.toml`) and its load checks, a
//! vehicle's pose (where its hull circles and seats are in the world), the
//! step an air vehicle takes in a tick, and where a body may be set down.
//! `tick/vehicles.rs` holds the vehicles themselves and runs them.
//!
//! A vehicle is the server's. Its speed is its kind's, its position and
//! heading are worked out here from the driver's Move (a direction and a
//! facing, nothing more), and a passenger is where their seat is. Nothing a
//! client sends is a position.
//!
//! Only the hull meets the world: a few circles in the vehicle's own frame,
//! each as tall as the kind's `top`. A step moves all of them together or
//! none of them (`step_air`), so a hull never comes apart on a wall.
//!
//! The vehicle's frame is Godot's: -z ahead, +x to its right, turned about
//! the vertical by `yaw` exactly as a body's `rotation.y` turns it.

use super::connection::Vec3f;
use super::obstacles::{Span, BODY_HEIGHT, BODY_RADIUS, P2};
use super::terrain::Terrain;
use super::{aoi, FLY_CEILING, TICK_DT, VEHICLE_MAX_HEIGHT};
use protocol::world::EntityId;
use renet::ClientId;
use serde::Deserialize;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const VEHICLES_TOML: &str = include_str!("../../data/vehicles.toml");

/// The slowest and fastest a vehicle kind may be, m/s. A load check holds
/// every kind inside them; lockstep with the client's vehicle table check.
pub const MIN_VEHICLE_SPEED: f32 = 5.0;
pub const MAX_VEHICLE_SPEED: f32 = 40.0;
/// The slowest and fastest a kind's heading may follow its driver, rad/s.
pub const MIN_TURN_RATE: f32 = 0.5;
pub const MAX_TURN_RATE: f32 = 20.0;
/// A hull is at most this many circles, each between these radii, none
/// further than this from the vehicle's middle.
pub const MAX_HULL_CIRCLES: usize = 8;
pub const MIN_HULL_RADIUS: f32 = BODY_RADIUS;
pub const MAX_HULL_RADIUS: f32 = 20.0;
pub const MAX_HULL_OFFSET: f32 = 40.0;
/// The most seats a kind may have. Far under the server's 64 connections
/// (`MAX_CLIENTS`); raised only on measured cost (the design's section 4).
pub const MAX_VEHICLE_CAPACITY: usize = 12;
/// The tallest a kind may be, m.
pub const MAX_VEHICLE_TOP: f32 = 40.0;
/// How near a body must be to take a seat: every kind's reach is in here, m.
pub const MIN_BOARDING_REACH: f32 = 1.0;
pub const MAX_BOARDING_REACH: f32 = 10.0;
/// The longest a kind may wait empty before it goes back into its deed, s.
pub const MAX_PARK_SECS: u32 = 3600;
/// A step is tested in pieces no longer than this many of the hull's
/// smallest radius, so no circle is ever carried across a wall between two
/// tests (a circle that moves less than its own diameter cannot skip one).
pub const SWEEP_PIECE: f32 = 1.5;
/// The most pieces a step is cut into. A load check holds every kind's
/// fastest step (its speed and its turn together) inside this many, so the
/// cost of a step is bounded whatever the kind.
pub const MAX_SWEEP_PIECES: usize = 4;
/// A vehicle moving faster than this takes no new passenger, m/s: you board
/// what is stopped or drifting, not what flies past.
pub const VEHICLE_BOARD_MAX_SPEED: f32 = super::RUN_SPEED;
/// A parked vehicle (nobody at the helm) tells the players who can see it
/// where it is this often; a driven one every tick.
pub const VEHICLE_KEEPALIVE: Duration = Duration::from_millis(500);
/// A step may rise onto ground this much higher than a tick's reach
/// (rounding on a slope), m.
const RISE_SLACK: f32 = 0.05;
/// How far under an underside a hull's top stops, m. Stopped exactly under
/// it, the base plus the kind's top can round to a hair over the underside
/// (a top of 2.6 m does; a body's 2 m never does): the hull then counts as
/// inside the solid, so it would not move from under it, and the next tick's
/// look for what is overhead would not see the solid at all, so a climb
/// would go on through it (the vehicle soak's first find, 2026-12-14).
pub const CEILING_GAP: f32 = 0.01;

/// What a vehicle moves through. Boats and carts come with their slices; a
/// table that names one before then does not load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Medium {
    Air,
}

/// One circle of a hull, in the vehicle's frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HullCircle {
    pub x: f32,
    pub z: f32,
    pub r: f32,
}

/// One seat, in the vehicle's frame: where a seated body's feet are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// The seat whose occupant drives.
pub const HELM: u8 = 0;

/// A row of `data/vehicles.toml`, checked (`VehicleKind::check`).
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleKind {
    pub id: String,
    pub name: String,
    pub medium: Medium,
    pub speed: f32,
    pub turn_rate: f32,
    pub top: f32,
    pub boarding_reach: f32,
    pub park_secs: u32,
    pub hull: Vec<HullCircle>,
    pub seats: Vec<Seat>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKind {
    id: String,
    name: String,
    medium: Medium,
    speed: f32,
    turn_rate: f32,
    top: f32,
    boarding_reach: f32,
    park_secs: u32,
    hull: Vec<[f32; 3]>,
    seats: Vec<[f32; 3]>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VehiclesFile {
    vehicle: Vec<RawKind>,
}

impl VehicleKind {
    /// The smallest radius in the hull.
    pub fn min_radius(&self) -> f32 {
        self.hull.iter().map(|c| c.r).fold(f32::INFINITY, f32::min)
    }

    /// How far the furthest hull circle's centre is from the vehicle's middle.
    pub fn max_offset(&self) -> f32 {
        self.hull
            .iter()
            .map(|c| (c.x * c.x + c.z * c.z).sqrt())
            .fold(0.0, f32::max)
    }

    /// Whether turning moves any part of the hull (a single circle on the
    /// vehicle's middle turns in place, so its heading is always free).
    pub fn turn_sweeps(&self) -> bool {
        self.hull.iter().any(|c| c.x != 0.0 || c.z != 0.0)
    }

    /// How far a hull circle can travel in one tick at most: the kind's speed
    /// and its turn together.
    pub fn max_travel_per_tick(&self) -> f32 {
        let dt = TICK_DT.as_secs_f32();
        self.speed * dt + self.max_offset() * self.turn_rate * dt
    }

    /// The heights the hull fills with its base at `base`, as the spans the
    /// obstacle rule asks with: body-height pieces stacked to the kind's top,
    /// the last one ending exactly there.
    pub fn spans(&self, base: f32) -> impl Iterator<Item = Span> + '_ {
        let n = ((self.top / BODY_HEIGHT).ceil() as usize).max(1);
        (0..n).map(move |k| {
            Span::in_air((base + k as f32 * BODY_HEIGHT).min(base + self.top - BODY_HEIGHT))
        })
    }

    /// Every load rule of the design's section 3.2 that slice 1a has a use
    /// for. The first one broken is the error.
    pub fn check(&self) -> Result<(), String> {
        let id = &self.id;
        let within = |what: &str, v: f32, lo: f32, hi: f32| {
            if v.is_finite() && (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(format!("{id}: {what} {v} is outside {lo} to {hi}"))
            }
        };
        if self.id.is_empty() || self.name.is_empty() {
            return Err(format!("a vehicle needs an id and a name (id {id:?})"));
        }
        within("speed", self.speed, MIN_VEHICLE_SPEED, MAX_VEHICLE_SPEED)?;
        within("turn_rate", self.turn_rate, MIN_TURN_RATE, MAX_TURN_RATE)?;
        within(
            "boarding_reach",
            self.boarding_reach,
            MIN_BOARDING_REACH,
            MAX_BOARDING_REACH,
        )?;
        if self.park_secs > MAX_PARK_SECS {
            return Err(format!(
                "{id}: park_secs {} is over {MAX_PARK_SECS}",
                self.park_secs
            ));
        }
        if self.hull.is_empty() || self.hull.len() > MAX_HULL_CIRCLES {
            return Err(format!(
                "{id}: a hull is 1 to {MAX_HULL_CIRCLES} circles, not {}",
                self.hull.len()
            ));
        }
        for c in &self.hull {
            within("a hull radius", c.r, MIN_HULL_RADIUS, MAX_HULL_RADIUS)?;
            within("a hull circle's x", c.x, -MAX_HULL_OFFSET, MAX_HULL_OFFSET)?;
            within("a hull circle's z", c.z, -MAX_HULL_OFFSET, MAX_HULL_OFFSET)?;
        }
        // One piece: every circle reaches the first through circles that
        // overlap (a hull in two parts would be two vehicles).
        let mut joined = vec![false; self.hull.len()];
        joined[0] = true;
        let mut grew = true;
        while grew {
            grew = false;
            for i in 0..self.hull.len() {
                if joined[i] {
                    continue;
                }
                let a = self.hull[i];
                let touches = self.hull.iter().zip(&joined).any(|(b, &j)| {
                    j && ((a.x - b.x).powi(2) + (a.z - b.z).powi(2)).sqrt() < a.r + b.r
                });
                if touches {
                    joined[i] = true;
                    grew = true;
                }
            }
        }
        if joined.iter().any(|j| !j) {
            return Err(format!("{id}: the hull's circles are not one piece"));
        }
        if self.seats.is_empty() || self.seats.len() > MAX_VEHICLE_CAPACITY {
            return Err(format!(
                "{id}: a vehicle has 1 to {MAX_VEHICLE_CAPACITY} seats, not {}",
                self.seats.len()
            ));
        }
        let mut highest_seat = 0.0_f32;
        for (n, s) in self.seats.iter().enumerate() {
            within("a seat's x", s.x, -MAX_HULL_OFFSET, MAX_HULL_OFFSET)?;
            within("a seat's z", s.z, -MAX_HULL_OFFSET, MAX_HULL_OFFSET)?;
            within("a seat's height", s.y, 0.0, MAX_VEHICLE_TOP)?;
            // A seated body is wholly inside one hull circle, so nothing the
            // hull clears can touch a passenger.
            let inside = self.hull.iter().any(|c| {
                ((s.x - c.x).powi(2) + (s.z - c.z).powi(2)).sqrt() + BODY_RADIUS <= c.r + 1e-4
            });
            if !inside {
                return Err(format!(
                    "{id}: seat {n} is not inside the hull by a body's radius"
                ));
            }
            highest_seat = highest_seat.max(s.y);
        }
        within("top", self.top, highest_seat + BODY_HEIGHT, MAX_VEHICLE_TOP)?;
        let pieces = (self.max_travel_per_tick() / (SWEEP_PIECE * self.min_radius())).ceil();
        if !(pieces <= MAX_SWEEP_PIECES as f32) {
            return Err(format!(
                "{id}: a tick moves its hull {:.2} m, more than {MAX_SWEEP_PIECES} pieces of {SWEEP_PIECE} radii: slow it or widen its smallest circle",
                self.max_travel_per_tick()
            ));
        }
        Ok(())
    }
}

/// A vehicle table from its text: every row checked, no id twice.
pub fn parse(text: &str) -> Result<Vec<VehicleKind>, String> {
    let file: VehiclesFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out: Vec<VehicleKind> = Vec::with_capacity(file.vehicle.len());
    for raw in file.vehicle {
        let kind = VehicleKind {
            id: raw.id,
            name: raw.name,
            medium: raw.medium,
            speed: raw.speed,
            turn_rate: raw.turn_rate,
            top: raw.top,
            boarding_reach: raw.boarding_reach,
            park_secs: raw.park_secs,
            hull: raw
                .hull
                .iter()
                .map(|&[x, z, r]| HullCircle { x, z, r })
                .collect(),
            seats: raw
                .seats
                .iter()
                .map(|&[x, y, z]| Seat { x, y, z })
                .collect(),
        };
        kind.check()?;
        if out.iter().any(|k| k.id == kind.id) {
            return Err(format!("{}: the id is in the table twice", kind.id));
        }
        out.push(kind);
    }
    Ok(out)
}

/// The zone's vehicle kinds (`data/vehicles.toml`). A table that does not
/// parse or breaks a rule is a bug in shipped data: it stops the boot.
pub fn kinds() -> &'static [VehicleKind] {
    static KINDS: OnceLock<Vec<VehicleKind>> = OnceLock::new();
    KINDS.get_or_init(|| {
        parse(VEHICLES_TOML)
            .unwrap_or_else(|e| panic!("vehicles.toml must be valid; fix the vehicle table: {e}"))
    })
}

/// The kind with this id, if the table has one.
pub fn kind(id: &str) -> Option<&'static VehicleKind> {
    kinds().iter().find(|k| k.id == id)
}

/// An angle wrapped into [-PI, PI), as a body's facing is kept.
pub fn wrap_angle(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// Where a vehicle is: the middle of its hull's base, and its heading.
#[derive(Debug, Clone, Copy)]
pub struct Pose {
    pub pos: Vec3f,
    pub yaw: f32,
}

impl Pose {
    /// A point of the vehicle's frame, on the ground plane of the world.
    pub fn to_world(&self, lx: f32, lz: f32) -> (f32, f32) {
        let (sin, cos) = self.yaw.sin_cos();
        (
            self.pos.x + lx * cos + lz * sin,
            self.pos.z - lx * sin + lz * cos,
        )
    }

    /// Where a body in `seat` is.
    pub fn seat(&self, seat: &Seat) -> Vec3f {
        let (x, z) = self.to_world(seat.x, seat.z);
        Vec3f {
            x,
            y: self.pos.y + seat.y,
            z,
        }
    }

    fn at_height(self, y: f32) -> Self {
        Pose {
            pos: Vec3f { y, ..self.pos },
            ..self
        }
    }
}

/// The floor under a point of an air vehicle whose base is at `y`: the
/// ground, the top of a standable solid under it, or the surface of the
/// water there (an air vehicle skims a lake; it does not dive).
pub fn air_floor(terrain: &Terrain, x: f32, z: f32, y: f32) -> f32 {
    let floor = terrain.support(x, z, y, 0.0);
    terrain
        .water_level(x, z)
        .map_or(floor, |level| floor.max(level))
}

/// The points a hull circle's ground is read at: its middle and four points
/// of its rim.
fn samples(x: f32, z: f32, r: f32) -> [(f32, f32); 5] {
    [(x, z), (x + r, z), (x - r, z), (x, z + r), (x, z - r)]
}

/// The floor under the whole hull at `pose`: the highest floor under any of
/// its circles (`air_floor` at each circle's samples).
pub fn hull_floor(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> f32 {
    let mut floor = f32::NEG_INFINITY;
    for c in &kind.hull {
        let (x, z) = pose.to_world(c.x, c.z);
        for (sx, sz) in samples(x, z, c.r) {
            floor = floor.max(air_floor(terrain, sx, sz, pose.pos.y));
        }
    }
    floor
}

/// Whether no solid stands in the hull at `pose`: every circle, over its
/// whole disc, from the hull's base to the kind's top.
pub fn hull_clear_of_solids(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> bool {
    let obstacles = terrain.obstacles();
    kind.hull.iter().all(|c| {
        let (x, z) = pose.to_world(c.x, c.z);
        kind.spans(pose.pos.y)
            .all(|span| obstacles.is_free_at(P2::new(x, z), c.r, span))
    })
}

/// Whether an air vehicle may be at `pose`: every hull circle's middle over
/// cells the flight map lets a flier be over, its base on or over the floor
/// under it, and no solid in it. What a summon asks of the spot, and what
/// the soak holds every vehicle to after every step.
pub fn air_pose_ok(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> bool {
    let map = terrain.flight_map();
    pose.pos.x.is_finite()
        && pose.pos.y.is_finite()
        && pose.pos.z.is_finite()
        && pose.yaw.is_finite()
        && kind.hull.iter().all(|c| {
            let (x, z) = pose.to_world(c.x, c.z);
            map.flyable(x, z)
        })
        && hull_floor(terrain, kind, pose) <= pose.pos.y + 1e-3
        && hull_clear_of_solids(terrain, kind, pose)
}

/// A piece of a step, at the height the step began at: every hull circle
/// over flyable cells, the ground under it no higher than the hull can climb
/// this tick (a cliff is climbed by climbing, not by flying into it), and no
/// solid in the hull.
fn passable(terrain: &Terrain, kind: &VehicleKind, pose: Pose, reach: f32) -> bool {
    let map = terrain.flight_map();
    let obstacles = terrain.obstacles();
    kind.hull.iter().all(|c| {
        let (x, z) = pose.to_world(c.x, c.z);
        map.flyable(x, z)
            && samples(x, z, c.r)
                .iter()
                .all(|&(sx, sz)| terrain.ground(sx, sz) <= pose.pos.y + reach + RISE_SLACK)
            && kind
                .spans(pose.pos.y)
                .all(|span| obstacles.is_free_at(P2::new(x, z), c.r, span))
    })
}

/// One candidate of a step: the hull moved by `(dx, dz)` and turned by
/// `turn` from `from`, then raised or lowered by `rise`. `None` when any
/// part of the hull would leave the flyable cells, meet a solid or a cliff
/// on the way (tested in pieces, `SWEEP_PIECE`), or find no room between the
/// floor and what hangs over it where it ends.
fn try_pose(
    terrain: &Terrain,
    kind: &VehicleKind,
    from: Pose,
    (dx, dz): (f32, f32),
    turn: f32,
    rise: f32,
    reach: f32,
) -> Option<Pose> {
    let obstacles = terrain.obstacles();
    if dx != 0.0 || dz != 0.0 || turn != 0.0 {
        let travel = (dx * dx + dz * dz).sqrt() + kind.max_offset() * turn.abs();
        let pieces = ((travel / (SWEEP_PIECE * kind.min_radius())).ceil() as usize)
            .clamp(1, MAX_SWEEP_PIECES);
        for k in 1..=pieces {
            let f = k as f32 / pieces as f32;
            let piece = Pose {
                pos: Vec3f {
                    x: from.pos.x + dx * f,
                    y: from.pos.y,
                    z: from.pos.z + dz * f,
                },
                yaw: wrap_angle(from.yaw + turn * f),
            };
            if !passable(terrain, kind, piece, reach) {
                return None;
            }
        }
    }
    let end = Pose {
        pos: Vec3f {
            x: from.pos.x + dx,
            y: from.pos.y,
            z: from.pos.z + dz,
        },
        yaw: wrap_angle(from.yaw + turn),
    };
    // The room where it ends: the floor under the hull, and the highest its
    // base may be: under the vehicle's ceiling over that floor (which comes
    // down at most a reach a tick when the ground falls away under a vehicle
    // high over it, so leaving a plateau is a descent, not a drop), under the
    // zone's, and under the underside of anything overhead by the kind's top.
    let floor = hull_floor(terrain, kind, end);
    let mut top = (floor + VEHICLE_MAX_HEIGHT)
        .max(from.pos.y - reach)
        .min(FLY_CEILING);
    // (Anything whose underside is within the gap of the hull's top is over
    // it, not in it: a hull that came in level a hair under a deck is seen
    // to be under one.)
    for c in &kind.hull {
        let (x, z) = end.to_world(c.x, c.z);
        if let Some(under) =
            obstacles.ceiling(P2::new(x, z), c.r, from.pos.y + kind.top - CEILING_GAP)
        {
            top = top.min(under - kind.top - CEILING_GAP);
        }
    }
    // A floor that would lift the hull's top into an underside (a deck, a
    // lintel, an arch) is no step: let through, the hull would be inside the
    // solid, and from there nothing overhead would stop a climb through it.
    if floor > top {
        return None;
    }
    let mut y = (from.pos.y + rise).min(top).max(floor);
    // Coming down, the hull may meet the side of something that stands under
    // its rim and under none of the points its floor was read at: then it
    // keeps its height. (Going up needs no second look: what is over the hull
    // is the ceiling above, and what stood beside it stopped the pieces.)
    if y < from.pos.y && !hull_clear_of_solids(terrain, kind, end.at_height(y)) {
        y = from.pos.y;
    }
    Some(end.at_height(y))
}

/// One tick of an air vehicle (the design's section 3.4): from `from`, along
/// `dir` (the driver's direction in the world, its length at most 1, the
/// vertical the driver's own) at the kind's speed, its heading following
/// `want_yaw` (the driver's facing) at the kind's turn rate.
///
/// The hull moves whole or not at all. The move and the turn together are
/// tried first; then the move along x alone and along z alone (so a hull
/// slides along the zone's edge or a wall instead of stopping dead); then the
/// turn in place; then, for a hull a turn sweeps, the same moves without the
/// turn; then it holds. Up and down it stays between the floor under its
/// hull and its ceiling.
///
/// - Across the ground every hull circle is held to the flight map's flyable
///   cells, and ground that rises more than a tick's reach under it is a wall.
/// - What stands on the ground stops the hull as it stops a body in the air:
///   a trunk, a wall, a roof above its base. It flies over a house, never
///   through it, and never with its top under a bridge it does not fit under.
pub fn step_air(
    terrain: &Terrain,
    kind: &VehicleKind,
    from: Pose,
    dir: Vec3f,
    want_yaw: f32,
    dt: f32,
) -> Pose {
    let dir = if dir.x.is_finite() && dir.y.is_finite() && dir.z.is_finite() {
        dir.clamp_length(1.0)
    } else {
        Vec3f::ZERO
    };
    let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
    let reach = kind.speed * dt;
    let max_turn = kind.turn_rate * dt;
    let turn = if want_yaw.is_finite() {
        wrap_angle(want_yaw - from.yaw).clamp(-max_turn, max_turn)
    } else {
        0.0
    };
    let (mx, mz) = (dir.x * reach, dir.z * reach);
    let rise = dir.y * reach;
    let moves = [(mx, mz), (mx, 0.0), (0.0, mz), (0.0, 0.0)];
    let turns = [turn, 0.0];
    let turns = if turn != 0.0 && kind.turn_sweeps() {
        &turns[..]
    } else {
        &turns[..1]
    };
    for &t in turns {
        for (i, &m) in moves.iter().enumerate() {
            // A move with one axis at zero is tried once.
            if moves[..i].contains(&m) {
                continue;
            }
            if let Some(pose) = try_pose(terrain, kind, from, m, t, rise, reach) {
                return pose;
            }
        }
    }
    from
}

/// Where a body over `(x, z)` may be set down, when it may: landable ground
/// (`FlightMap::landable`, ground a foot reaches from the town), dry, bare
/// (no top of a standable solid there: a crag, a roof or a tor's tier may be
/// one no foot reaches, and the proof that nobody climbs out of the zone
/// covers only tops reached from the ground), and room for a body. The spot
/// is on the ground. Everyone who leaves a vehicle goes to a spot this
/// answered for, never to wherever their seat happened to be
/// (`Obstacles::place` is not the tool: it climbs onto tops and searches
/// through walls).
pub fn landing_spot(terrain: &Terrain, x: f32, z: f32) -> Option<Vec3f> {
    if !(x.is_finite() && z.is_finite()) {
        return None;
    }
    let ground = terrain.ground(x, z);
    let bare = terrain
        .obstacles()
        .stand_top(P2::new(x, z), f32::MAX)
        .is_none_or(|top| top <= ground);
    (terrain.flight_map().landable(x, z)
        && terrain.water_level(x, z).is_none()
        && bare
        && terrain
            .obstacles()
            .is_free_at(P2::new(x, z), BODY_RADIUS, Span::on_foot(ground)))
    .then_some(Vec3f { x, y: ground, z })
}

/// A vehicle in the world (slice 1a: seats only).
#[derive(Debug, Clone)]
pub struct Vehicle {
    pub id: EntityId,
    pub kind: &'static VehicleKind,
    /// The player whose deed summoned it.
    pub owner: ClientId,
    /// That deed's item path: a vehicle whose owner no longer holds it ends.
    pub deed: &'static str,
    pub pose: Pose,
    /// Who sits where; the first seat is the helm.
    pub seats: Vec<Option<ClientId>>,
    /// The last spot under the hull's middle a body could be set down on
    /// (`landing_spot`): where everyone aboard goes when the vehicle ends,
    /// and where anyone aboard is saved.
    pub set_down: Vec3f,
    /// Rises with every step taken: the watchers' interpolation.
    pub sequence: u32,
    /// The sequence of the driver's last Move taken into `pose`.
    pub driver_ack: u32,
    /// How fast it moved over the last tick, m/s.
    pub speed_now: f32,
    /// Since when nobody has been aboard.
    pub empty_since: Option<Instant>,
    /// The AOI cell of `pose`: who can see the vehicle, and the cell of
    /// everyone aboard it.
    pub cell: aoi::Cell,
    /// The position fan's gate: when and what was last sent.
    pub last_sent_at: Option<Instant>,
}

impl Vehicle {
    pub fn helm(&self) -> Option<ClientId> {
        self.seats.first().copied().flatten()
    }

    pub fn occupants(&self) -> impl Iterator<Item = ClientId> + '_ {
        self.seats.iter().filter_map(|s| *s)
    }

    pub fn is_empty(&self) -> bool {
        self.seats.iter().all(Option::is_none)
    }

    pub fn seat_of(&self, cid: ClientId) -> Option<u8> {
        self.seats
            .iter()
            .position(|s| *s == Some(cid))
            .map(|i| i as u8)
    }

    /// How high the hull's base is over the floor under it.
    pub fn height_over_floor(&self, terrain: &Terrain) -> f32 {
        self.pose.pos.y - hull_floor(terrain, self.kind, self.pose)
    }
}

/// A fresh vehicle id. Never reused, like every other entity id.
pub fn mint_vehicle_id() -> EntityId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_VEHICLE_ID: AtomicU64 = AtomicU64::new(protocol::world::VEHICLE_ID_BASE);
    NEXT_VEHICLE_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::world::obstacles::{Obstacles, Prism, FLAG_SIGHT, FLAG_STAND, FLAG_WALK};
    use rand::{Rng, SeedableRng};

    const V: fn(f32, f32, f32) -> Vec3f = |x, y, z| Vec3f { x, y, z };
    const DT: f32 = 0.05;

    pub(crate) fn griffon() -> &'static VehicleKind {
        kind("griffon").expect("the griffon is in the table")
    }

    pub(crate) fn gyrocopter() -> &'static VehicleKind {
        kind("gyrocopter").expect("the gyrocopter is in the table")
    }

    /// A long, tall test hull: three circles in a row (the bow 3 m ahead of
    /// the middle), 6 m tall, slow to turn.
    pub(crate) fn barge() -> VehicleKind {
        let kind = VehicleKind {
            id: "barge".into(),
            name: "Test Barge".into(),
            medium: Medium::Air,
            speed: 10.0,
            turn_rate: 1.0,
            top: 6.0,
            boarding_reach: 4.0,
            park_secs: 300,
            hull: vec![
                HullCircle {
                    x: 0.0,
                    z: -3.0,
                    r: 1.6,
                },
                HullCircle {
                    x: 0.0,
                    z: 0.0,
                    r: 1.6,
                },
                HullCircle {
                    x: 0.0,
                    z: 3.0,
                    r: 1.6,
                },
            ],
            seats: vec![
                Seat {
                    x: 0.0,
                    y: 0.5,
                    z: -3.0,
                },
                Seat {
                    x: 0.0,
                    y: 0.5,
                    z: 0.0,
                },
                Seat {
                    x: 0.0,
                    y: 0.5,
                    z: 3.0,
                },
            ],
        };
        kind.check().expect("the test barge is a valid kind");
        kind
    }

    fn at(x: f32, y: f32, z: f32, yaw: f32) -> Pose {
        Pose {
            pos: V(x, y, z),
            yaw,
        }
    }

    fn floor_prism(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Prism {
        let mut p = Prism::rect(x0, z0, x1, z1, base, top);
        p.flags |= FLAG_STAND;
        p
    }

    fn flat_with(prisms: &[Prism]) -> Terrain {
        let obstacles = Obstacles::from_prisms(prisms).expect("valid prisms");
        Terrain::flat(40, 10.0, 0.0).with_obstacles(std::sync::Arc::new(obstacles))
    }

    /// A 20 x 20 grid of 10 m cells (-100 to 100) with mountains `wall` high
    /// round the outer three rings of cells, a floor at 0 inside.
    pub(crate) fn basin(wall: f32) -> Terrain {
        let n = 21;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 0..n {
                if ix.min(iz).min(n - 1 - ix).min(n - 1 - iz) < 3 {
                    h[iz * n + ix] = wall;
                }
            }
        }
        Terrain::from_heights(20, 10.0, [0.0; 3], 0.0, h).expect("a valid ground")
    }

    // ── The table ────────────────────────────────────────────────────────

    /// The shipped table loads, and holds the three kinds of slice 1a: two
    /// single seats and one that carries a passenger.
    #[test]
    fn the_shipped_table_loads() {
        assert_eq!(griffon().seats.len(), 1);
        assert_eq!(kind("ornithopter").map(|k| k.seats.len()), Some(1));
        assert_eq!(gyrocopter().seats.len(), 2);
        assert!(kind("zeppelin").is_none());
        for k in kinds() {
            assert_eq!(k.medium, Medium::Air);
        }
    }

    const GOOD: &str = r#"
[[vehicle]]
id = "kite"
name = "Kite"
medium = "air"
speed = 16.0
turn_rate = 6.0
top = 2.0
boarding_reach = 4.0
park_secs = 0
hull = [[0.0, 0.0, 0.5]]
seats = [[0.0, 0.0, 0.0]]
"#;

    /// Every load rule refuses a kind planted to break it, and the good row
    /// they are all cut from loads.
    #[test]
    fn a_bad_kind_does_not_load() {
        assert!(parse(GOOD).is_ok(), "{:?}", parse(GOOD));
        let bad = |from: &str, to: &str, why: &str| {
            assert!(GOOD.contains(from), "the good row has no {from:?}");
            let text = GOOD.replace(from, to);
            assert!(parse(&text).is_err(), "loaded: {why}");
        };
        bad("speed = 16.0", "speed = 400.0", "too fast");
        bad("speed = 16.0", "speed = 1.0", "too slow");
        bad("speed = 16.0", "speed = nan", "a speed that is no number");
        bad("turn_rate = 6.0", "turn_rate = 0.0", "never turns");
        bad("turn_rate = 6.0", "turn_rate = 90.0", "turns too fast");
        bad("top = 2.0", "top = 1.0", "lower than a seated body");
        bad("top = 2.0", "top = 400.0", "too tall");
        bad(
            "boarding_reach = 4.0",
            "boarding_reach = 100.0",
            "boarded from across a field",
        );
        bad("park_secs = 0", "park_secs = 100000", "parked for a day");
        bad("hull = [[0.0, 0.0, 0.5]]", "hull = []", "no hull");
        bad(
            "hull = [[0.0, 0.0, 0.5]]",
            "hull = [[0.0, 0.0, 0.1]]",
            "a hull thinner than a body",
        );
        bad(
            "hull = [[0.0, 0.0, 0.5]]",
            "hull = [[0.0, 0.0, 0.5], [0.0, 9.0, 0.5]]",
            "a hull in two pieces",
        );
        bad("seats = [[0.0, 0.0, 0.0]]", "seats = []", "no seat");
        bad(
            "seats = [[0.0, 0.0, 0.0]]",
            "seats = [[3.0, 0.0, 0.0]]",
            "a seat outside the hull",
        );
        bad(
            "seats = [[0.0, 0.0, 0.0]]",
            "seats = [[0.2, 0.0, 0.0]]",
            "a seated body past the hull's edge",
        );
        bad(
            "seats = [[0.0, 0.0, 0.0]]",
            "seats = [[0.0, 1.0, 0.0]]",
            "a head over the kind's top",
        );
        bad("medium = \"air\"", "medium = \"lava\"", "an unknown medium");
        bad(
            "park_secs = 0",
            "park_secs = 0\narmor = 5",
            "an unknown key",
        );
        bad("id = \"kite\"", "id = \"\"", "no id");
        // More seats than any vehicle may have.
        let crowd = vec!["[0.0, 0.0, 0.0]"; MAX_VEHICLE_CAPACITY + 1].join(", ");
        bad(
            "seats = [[0.0, 0.0, 0.0]]",
            &format!("seats = [{crowd}]"),
            "over capacity",
        );
        // The same id twice.
        let twice = format!("{GOOD}{GOOD}");
        assert!(parse(&twice).is_err(), "the same id twice loaded");
        // A hull that a tick would carry further than the sweep can test: a
        // long one that is fast and turns fast (its far end swings 9 m a
        // tick). The same hull loads when it is slower.
        let long = GOOD.replace(
            "hull = [[0.0, 0.0, 0.5]]",
            "hull = [[0.0, 0.0, 1.0], [0.0, 1.5, 1.0], [0.0, 3.0, 1.0], [0.0, 4.5, 1.0], \
             [0.0, 6.0, 1.0], [0.0, 7.5, 1.0], [0.0, 9.0, 1.0]]",
        );
        assert!(parse(&long).is_ok(), "{:?}", parse(&long));
        let fast = long.replace(
            "speed = 16.0\nturn_rate = 6.0",
            "speed = 40.0\nturn_rate = 20.0",
        );
        assert_ne!(fast, long);
        assert!(
            parse(&fast).is_err(),
            "loaded: a step longer than its sweep"
        );
    }

    /// The spans a hull is tested over cover it from its base to its top and
    /// no further.
    #[test]
    fn the_hull_is_tested_from_its_base_to_its_top() {
        let feet = |k: &VehicleKind| k.spans(10.0).map(|s| s.feet).collect::<Vec<_>>();
        let one = VehicleKind {
            top: BODY_HEIGHT,
            ..griffon().clone()
        };
        assert_eq!(feet(&one), vec![10.0]);
        let g = feet(gyrocopter());
        assert_eq!(g.len(), 2);
        assert!(
            (g[0] - 10.0).abs() < 1e-6 && (g[1] - 10.6).abs() < 1e-5,
            "{g:?}"
        );
        let b = feet(&barge());
        assert_eq!(b.len(), 3);
        assert!((b[2] + BODY_HEIGHT - 16.0).abs() < 1e-5, "{b:?}");
    }

    /// A seat is where the vehicle's frame puts it at every heading: ahead
    /// is -z at yaw 0, and a quarter turn left (yaw +90 degrees) puts ahead
    /// at -x, as a body's facing does.
    #[test]
    fn a_seat_follows_the_heading() {
        let bow = Seat {
            x: 0.0,
            y: 0.5,
            z: -3.0,
        };
        let near = |a: Vec3f, b: Vec3f| a.distance_to(b) < 1e-4;
        let quarter = std::f32::consts::FRAC_PI_2;
        assert!(near(
            at(10.0, 5.0, 20.0, 0.0).seat(&bow),
            V(10.0, 5.5, 17.0)
        ));
        assert!(near(
            at(10.0, 5.0, 20.0, quarter).seat(&bow),
            V(7.0, 5.5, 20.0)
        ));
        assert!(near(
            at(10.0, 5.0, 20.0, 2.0 * quarter).seat(&bow),
            V(10.0, 5.5, 23.0)
        ));
        assert!(near(
            at(10.0, 5.0, 20.0, -quarter).seat(&bow),
            V(13.0, 5.5, 20.0)
        ));
    }

    // ── The step: one seat (what a rider's mount did) ────────────────────

    fn fly(t: &Terrain, k: &VehicleKind, p: Pose, dir: Vec3f) -> Pose {
        step_air(t, k, p, dir.clamp_length(1.0), p.yaw, DT)
    }

    /// Flown hard at the mountains, a vehicle ends where the flight map
    /// holds it and never over the plate's rim, however long it presses;
    /// climbing, it stops `VEHICLE_MAX_HEIGHT` over its floor.
    #[test]
    fn a_vehicle_is_held_inside_the_zone_and_under_its_ceiling() {
        let t = basin(400.0);
        let map = t.flight_map();
        let k = griffon();
        let mut p = at(0.0, 1.0, 0.0, 0.0);
        for _ in 0..4000 {
            p = fly(&t, k, p, V(-1.0, 1.0, -1.0));
            assert!(
                map.flyable(p.pos.x, p.pos.z),
                "left the flyable cells at {p:?}"
            );
            let floor = hull_floor(&t, k, p);
            assert!(
                p.pos.y <= floor + VEHICLE_MAX_HEIGHT + 1e-3,
                "above the ceiling at {p:?}"
            );
            assert!(p.pos.y >= floor - 1e-3, "under the floor at {p:?}");
        }
        assert!(p.pos.x > -100.0 && p.pos.z > -100.0);
        assert!(p.pos.x < -20.0, "never flew anywhere: {p:?}");
    }

    /// Ground rising faster than the hull can climb in a tick is a wall:
    /// flown straight at a cliff it stops; climbing, it goes up and over.
    #[test]
    fn a_cliff_is_climbed_not_flown_into() {
        // A 30 m step at x = 0 across the whole floor.
        let n = 21;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 10..n {
                h[iz * n + ix] = 30.0;
            }
        }
        let t = Terrain::from_heights(20, 10.0, [0.0; 3], 0.0, h).expect("a valid ground");
        let k = griffon();
        let mut p = at(-20.0, 0.0, 0.0, 0.0);
        for _ in 0..200 {
            p = fly(&t, k, p, V(1.0, 0.0, 0.0));
        }
        assert!(p.pos.x < 0.0 && p.pos.y < 1.0, "flew into the cliff: {p:?}");
        for _ in 0..400 {
            p = fly(&t, k, p, V(1.0, 1.0, 0.0));
        }
        assert!(
            p.pos.x > 10.0 && p.pos.y >= 30.0,
            "never got over the top: {p:?}"
        );
    }

    /// A house stops a vehicle flying at it low, and is flown over high; a
    /// vehicle coming down onto its roof lands on the roof, never inside it.
    #[test]
    fn a_vehicle_flies_over_a_house_and_never_through_it() {
        let t = flat_with(&[floor_prism(10.0, -10.0, 20.0, 10.0, 0.0, 6.0)]);
        let k = griffon();
        let mut low = at(0.0, 1.0, 0.0, 0.0);
        for _ in 0..200 {
            low = fly(&t, k, low, V(1.0, 0.0, 0.0));
        }
        assert!(low.pos.x < 10.0, "flew through the wall: {low:?}");
        assert!(low.pos.x > 9.0, "stopped short of the wall: {low:?}");
        let mut high = at(0.0, 8.0, 0.0, 0.0);
        for _ in 0..60 {
            high = fly(&t, k, high, V(1.0, 0.0, 0.0));
        }
        assert!(high.pos.x > 20.0, "did not clear the roof: {high:?}");
        let mut down = at(15.0, 12.0, 0.0, 0.0);
        for _ in 0..100 {
            down = fly(&t, k, down, V(0.0, -1.0, 0.0));
        }
        assert!(
            (down.pos.y - 6.0).abs() < 1e-3,
            "came down through the roof: {down:?}"
        );
    }

    /// Ground rising under a deck is no way into it: a vehicle skimming the
    /// slope stops where its top would meet the underside, nothing it presses
    /// lifts it into the solid, and no step throws it sideways.
    #[test]
    fn a_vehicle_never_puts_its_top_into_an_underside() {
        // A 40 m plate of 1 m cells, its ground rising 1 m in 10 along +x
        // from x = 0; a deck from x = 4 to 8, its underside 0.6 m over the
        // griffon's top as it stands at x = 0 (so it fits under the near
        // edge and not under the far one), 0.4 m thick.
        let n = 41;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 0..n {
                h[iz * n + ix] = (ix as f32 - 20.0).max(0.0) * 0.1;
            }
        }
        let k = griffon();
        let (under, over) = (k.top + 0.6, k.top + 1.0);
        let obstacles = Obstacles::from_prisms(&[floor_prism(4.0, -10.0, 8.0, 10.0, under, over)])
            .expect("one prism");
        let t = Terrain::from_heights(40, 1.0, [0.0; 3], 0.0, h)
            .expect("a valid ground")
            .with_obstacles(std::sync::Arc::new(obstacles));
        let reach = k.speed * DT;
        let mut p = at(0.0, 0.0, 0.0, 0.0);
        for step in 0..600 {
            let dir = if step < 300 {
                V(1.0, 0.0, 0.0)
            } else {
                V(1.0, 1.0, 0.0)
            };
            let next = fly(&t, k, p, dir);
            let moved = ((next.pos.x - p.pos.x).powi(2) + (next.pos.z - p.pos.z).powi(2)).sqrt();
            assert!(
                moved <= reach + 1e-3,
                "thrown from {p:?} to {next:?} (step {step})"
            );
            p = next;
            let over_deck = p.pos.x > 4.0 - BODY_RADIUS && p.pos.x < 8.0 + BODY_RADIUS;
            assert!(
                !over_deck || p.pos.y + k.top <= under + 1e-3 || p.pos.y >= over - 1e-3,
                "top inside the deck at {p:?} (step {step})"
            );
        }
    }

    /// A hull that climbs until something overhead stops it stops a hair
    /// under it, whatever the heights round to: it is not in the solid (it
    /// still flies out from under it), and pressing on never takes it
    /// through. With a top of 2.6 m, the base plus the top rounded to over
    /// the underside at about one height in three, and from there the next
    /// tick did not see the deck at all (the vehicle soak's first find).
    #[test]
    fn a_hull_stops_a_hair_under_a_deck_and_still_moves() {
        let long = barge();
        for kind in [gyrocopter(), griffon(), &long] {
            let reach = kind.speed * DT;
            for n in 0..300 {
                let under = kind.top + 0.5 + n as f32 * 0.037_31;
                let t = flat_with(&[floor_prism(-12.0, -12.0, 12.0, 12.0, under, under + 0.3)]);
                let mut p = at(0.0, 0.0, 0.0, 0.0);
                for _ in 0..(under / reach) as usize + 20 {
                    p = fly(&t, kind, p, V(0.0, 1.0, 0.0));
                    assert!(
                        air_pose_ok(&t, kind, p),
                        "{} in the deck at {p:?}, its underside at {under}",
                        kind.id
                    );
                    assert!(
                        p.pos.y + kind.top <= under,
                        "{} with its top over the underside ({under}) at {p:?}",
                        kind.id
                    );
                }
                assert!(
                    p.pos.y + kind.top >= under - 2.0 * CEILING_GAP,
                    "{} stopped short of the underside ({under}) at {p:?}",
                    kind.id
                );
                let out = fly(&t, kind, p, V(1.0, 0.0, 0.0));
                assert!(
                    out.pos.x > p.pos.x + 0.5 * reach,
                    "{} stuck under the deck ({under}) at {p:?}",
                    kind.id
                );
            }
        }
    }

    /// Flown off a plateau's edge high over it, a vehicle comes down at most
    /// a tick's reach a tick toward its new ceiling, not all at once.
    #[test]
    fn a_vehicle_off_a_plateau_comes_down_a_reach_a_tick() {
        let n = 41;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 0..20 {
                h[iz * n + ix] = 100.0;
            }
        }
        let t = Terrain::from_heights(40, 10.0, [0.0; 3], 0.0, h).expect("a valid ground");
        let k = griffon();
        let reach = k.speed * DT;
        let mut p = at(-20.0, 100.0 + VEHICLE_MAX_HEIGHT, 0.0, 0.0);
        for _ in 0..400 {
            let next = fly(&t, k, p, V(1.0, 0.0, 0.0));
            assert!(
                next.pos.y >= p.pos.y - reach - 1e-3,
                "dropped {} m in a tick",
                p.pos.y - next.pos.y
            );
            p = next;
        }
        assert!(p.pos.x > 50.0, "never flew off the edge: {p:?}");
        assert!(
            p.pos.y <= hull_floor(&t, k, p) + VEHICLE_MAX_HEIGHT + 1e-3,
            "never came down: {p:?}"
        );
    }

    /// A body is set down only on bare ground a foot reaches: never on a top
    /// (a crag, a roof) whatever the cell under it, never under one, never
    /// beside a solid it would stand inside, and never on the mountains.
    #[test]
    fn a_body_is_set_down_on_bare_reachable_ground_only() {
        let t = flat_with(&[
            floor_prism(10.0, -2.0, 14.0, 2.0, 0.0, 17.0),
            // A bridge's deck over open ground: no setting down under it
            // either (its top is over the spot).
            floor_prism(-20.0, -2.0, -10.0, 2.0, 2.5, 3.0),
        ]);
        assert!(
            landing_spot(&t, -15.0, 0.0).is_none(),
            "set down under the bridge"
        );
        assert!(
            landing_spot(&t, 12.0, 0.0).is_none(),
            "set down on the crag's top"
        );
        assert!(
            landing_spot(&t, 10.0 - BODY_RADIUS * 0.5, 0.0).is_none(),
            "set down half inside the crag"
        );
        assert!(landing_spot(&t, f32::NAN, 0.0).is_none());
        let beside = landing_spot(&t, 0.0, 0.0).expect("bare ground");
        assert!(beside.y.abs() < 1e-3);
        let walled = basin(400.0);
        assert!(landing_spot(&walled, 0.0, 0.0).is_some(), "the town");
        assert!(
            landing_spot(&walled, -90.0, -90.0).is_none(),
            "the mountains are no landing"
        );
    }

    // ── The step: a hull of several circles ──────────────────────────────

    /// The pose is taken whole or not at all: flown bow first at a wall, a
    /// long hull stops with its bow circle short of it, and every step leaves
    /// the whole hull clear (no circle is ever moved on its own).
    #[test]
    fn a_long_hull_stops_whole_at_a_wall() {
        // A wall across the way at z = -20 (the barge faces -z at yaw 0).
        let t = flat_with(&[floor_prism(-30.0, -22.0, 30.0, -20.0, 0.0, 12.0)]);
        let k = barge();
        let mut p = at(0.0, 1.0, 0.0, 0.0);
        for step in 0..300 {
            p = step_air(&t, &k, p, V(0.0, 0.0, -1.0), 0.0, DT);
            assert!(
                air_pose_ok(&t, &k, p),
                "the hull is in the wall at {p:?} (step {step})"
            );
        }
        // The bow circle (3 m ahead, 1.6 m round) stops short of the wall by
        // less than one step (a step is taken whole or not at all).
        let touching = -20.0 + 3.0 + 1.6;
        let reach = k.speed * DT;
        assert!(
            p.pos.z >= touching - 1e-3 && p.pos.z <= touching + reach + 1e-3,
            "stopped at {p:?}"
        );
    }

    /// A turn that would swing the hull into a wall is refused, and the same
    /// turn is taken once the hull has room.
    #[test]
    fn a_turn_into_a_wall_is_refused() {
        // A wall along the barge's left side, 2 m from its middle line.
        let t = flat_with(&[floor_prism(-4.0, -30.0, -2.0, 30.0, 0.0, 12.0)]);
        let k = barge();
        let quarter = std::f32::consts::FRAC_PI_2;
        let mut p = at(0.0, 1.0, 0.0, 0.0);
        for step in 0..200 {
            p = step_air(&t, &k, p, Vec3f::ZERO, quarter, DT);
            assert!(
                air_pose_ok(&t, &k, p),
                "swung into the wall at {p:?} (step {step})"
            );
        }
        // Its bow could swing only until it met the wall: far short of the
        // quarter turn asked for.
        assert!(p.yaw.abs() < 0.5, "turned through the wall: {p:?}");
        // Out in the open the same turn completes.
        let mut free = at(20.0, 1.0, 0.0, 0.0);
        for _ in 0..200 {
            free = step_air(&t, &k, free, Vec3f::ZERO, quarter, DT);
        }
        assert!((free.yaw - quarter).abs() < 1e-3, "never turned: {free:?}");
    }

    /// What fits under a bridge is decided by the kind's top: the 6 m barge
    /// is stopped by a deck 4 m up that a 2 m griffon flies under.
    #[test]
    fn a_tall_hull_does_not_pass_under_a_low_bridge() {
        // A deck across the way from z = -24 to -20, underside 4 m, top 5 m.
        let t = flat_with(&[floor_prism(-30.0, -24.0, 30.0, -20.0, 4.0, 5.0)]);
        let k = barge();
        let mut tall = at(0.0, 0.0, 0.0, 0.0);
        for step in 0..300 {
            tall = step_air(&t, &k, tall, V(0.0, 0.0, -1.0), 0.0, DT);
            assert!(
                air_pose_ok(&t, &k, tall),
                "the barge is in the deck at {tall:?} (step {step})"
            );
        }
        assert!(tall.pos.z > -20.0 + 3.0, "the barge went under: {tall:?}");
        let small = griffon();
        let mut low = at(0.0, 0.0, 0.0, 0.0);
        for _ in 0..300 {
            low = step_air(&t, small, low, V(0.0, 0.0, -1.0), 0.0, DT);
        }
        assert!(low.pos.z < -24.0, "the griffon never got under: {low:?}");
        // And the barge cannot be lowered onto the deck's edge from above
        // into it either: it comes to rest on the deck.
        let mut over = at(0.0, 9.0, -22.0, 0.0);
        for step in 0..100 {
            over = step_air(&t, &k, over, V(0.0, -1.0, 0.0), 0.0, DT);
            assert!(
                air_pose_ok(&t, &k, over),
                "lowered into the deck at {over:?} (step {step})"
            );
        }
        assert!((over.pos.y - 5.0).abs() < 1e-3, "rests at {over:?}");
    }

    /// The bow of a long hull does not hang over ground higher than its
    /// base: the floor under a hull is the highest under any of its circles.
    #[test]
    fn a_hull_rests_on_the_highest_ground_under_it() {
        // A shelf 3 m high from x = 5 on; the barge lies along x (yaw -90
        // degrees puts its bow at +x).
        let n = 41;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 25..n {
                h[iz * n + ix] = 3.0;
            }
        }
        let t = Terrain::from_heights(40, 1.0, [0.0; 3], 0.0, h).expect("a valid ground");
        let k = barge();
        let yaw = -std::f32::consts::FRAC_PI_2;
        // Its middle at x = 3: the bow circle (centre x = 6) is over the shelf.
        let mut p = at(3.0, 8.0, 0.0, yaw);
        for _ in 0..200 {
            p = step_air(&t, &k, p, V(0.0, -1.0, 0.0), yaw, DT);
        }
        assert!((p.pos.y - 3.0).abs() < 1e-3, "sank past the shelf: {p:?}");
    }

    // ── The step's fixtures: what holds the client's copy of the step ───

    /// The fixtures' ground: a plate of 32 cells of 5 m (x and z from -80 to
    /// 80) whose height depends on x alone, so both triangles of every cell
    /// lie in one plane and the client's check reads the same ground as a
    /// line through these heights. West to east: a bank 6.5 m high whose
    /// sides rise faster than a hull resting on them can fly up, a trench
    /// 6 m deep (a lake lies in part of it), a flat, a ramp up to a shelf
    /// 8 m high, a cliff 30 m high to a plateau no foot reaches, and a cliff
    /// back down.
    const FIXTURE_CELLS: usize = 32;
    const FIXTURE_CELL: f32 = 5.0;
    const FIXTURE_FLOOR: f32 = -10.0;
    #[rustfmt::skip]
    const FIXTURE_PROFILE: [f32; FIXTURE_CELLS + 1] = [
        // x = -80 to -60
        0.0, 0.0, 0.0, 0.0, 0.0,
        // -55: the bank's crest
        6.5,
        // -50 to -30: the trench
        0.0, -3.0, -6.0, -3.0, 0.0,
        // -25 to 10: the flat
        0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        // 15 and 20: the ramp; 25 and 30: the shelf
        4.0, 8.0, 8.0, 8.0,
        // 35 to 50: the plateau
        38.0, 38.0, 38.0, 38.0,
        // 55 to 80
        0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    ];
    /// The lake in the trench: its level, its centre and its radius.
    const FIXTURE_WATER: (f32, [f32; 2], f32) = (-1.0, [-40.0, 0.0], 20.0);
    /// How many cases of each kind the file holds.
    const FIXTURE_STEPS: usize = 800;
    const FIXTURE_FLOORS: usize = 150;
    /// How far a replayed answer may be from the held one, metres and
    /// radians: the sums are the same on every build, their last bit (a
    /// sine's, a cosine's) is not.
    const FIXTURE_NEAR: f32 = 5e-4;
    /// Where the cases start: well inside the plate, so no hull leaves the
    /// flyable cells (the client holds no flight map; `step_fixtures` checks
    /// the whole of this is flyable).
    const FIXTURE_HALF_X: f32 = 60.0;
    const FIXTURE_HALF_Z: f32 = 40.0;

    const FIXTURE_HEADER: &str = "\
# Written by `cargo test` (world/vehicles.rs, step_fixtures); do not edit.
# Regenerate with PD_WRITE_FIXTURES=1 after a deliberate change to the step.
# What one tick (0.05 s) of an air vehicle's step answers over a small scenery,
# for the client's tools/check_vehicle_step.gd to replay through its copy.
# ground cells cell_size floor h0 .. hn  (a plate centred on the origin; the
#   height depends on x alone: a line through these heights, the first at
#   x = -cells * cell_size / 2; never under the floor)
# water level centre_x centre_z reach  (over ground lower than the level,
#   within reach of the centre)
# prism flags base top sight_scale n x z ...
# kind id speed turn_rate top n x z r ...
# step kind x y z yaw dir_x dir_y dir_z want_yaw -> x y z yaw
# floor kind x y z yaw -> the floor under the hull
";

    /// A wide test hull: two circles abreast and one behind them, so the
    /// fixtures hold a hull circle off the centre line (no shipped kind has
    /// one).
    fn raft() -> VehicleKind {
        let kind = VehicleKind {
            id: "raft".into(),
            name: "Test Raft".into(),
            medium: Medium::Air,
            speed: 12.0,
            turn_rate: 4.0,
            top: 2.5,
            boarding_reach: 4.0,
            park_secs: 300,
            hull: vec![
                HullCircle {
                    x: -1.2,
                    z: 0.0,
                    r: 1.0,
                },
                HullCircle {
                    x: 1.2,
                    z: 0.0,
                    r: 1.0,
                },
                HullCircle {
                    x: 0.0,
                    z: 1.5,
                    r: 1.0,
                },
            ],
            seats: vec![
                Seat {
                    x: -1.2,
                    y: 0.4,
                    z: 0.0,
                },
                Seat {
                    x: 1.2,
                    y: 0.4,
                    z: 0.0,
                },
                Seat {
                    x: 0.0,
                    y: 0.4,
                    z: 1.5,
                },
            ],
        };
        kind.check().expect("the test raft is a valid kind");
        kind
    }

    /// A height to three places, as the fixtures' prisms are written.
    fn snap3(v: f32) -> f32 {
        (v * 1000.0).round() / 1000.0
    }

    /// The fixtures' scenery on `ground`: houses and blocks to land on and be
    /// stopped by, decks and beams to pass under or not, columns, crowns
    /// (sight only: nothing a vehicle meets), thin walls and low decks over
    /// the slopes; and which of them are the thin walls. Corners are written
    /// out, so no cosine's last bit can differ between builds.
    fn fixture_prisms(ground: &Terrain, rng: &mut rand::rngs::StdRng) -> (Vec<Prism>, Vec<usize>) {
        const HEX: [(f32, f32); 6] = [
            (1.0, 0.0),
            (0.5, 0.866),
            (-0.5, 0.866),
            (-1.0, 0.0),
            (-0.5, -0.866),
            (0.5, -0.866),
        ];
        let mut prisms = Vec::new();
        for i in 0..72 {
            let x = snap3(rng.gen_range(-58.0..58.0));
            let z = snap3(rng.gen_range(-38.0..38.0));
            let g = snap3(ground.ground(x, z));
            let mut prism = if i % 4 == 3 {
                let r: f32 = rng.gen_range(0.3..1.4);
                Prism {
                    corners: HEX
                        .iter()
                        .map(|(cx, cz)| P2::new(snap3(x + cx * r), snap3(z + cz * r)))
                        .collect(),
                    ..Prism::rect(0.0, 0.0, 1.0, 1.0, 0.0, 1.0)
                }
            } else {
                Prism::rect(
                    x,
                    z,
                    snap3(x + rng.gen_range(0.5..9.0)),
                    snap3(z + rng.gen_range(0.5..9.0)),
                    0.0,
                    1.0,
                )
            };
            match i % 6 {
                // A house or a block: a floor.
                0 | 3 => {
                    prism.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                    prism.base = g;
                    prism.top = snap3(g + rng.gen_range(1.0..9.0));
                }
                // A deck: a floor with its underside off the ground.
                1 => {
                    prism.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                    prism.base = snap3(g + rng.gen_range(2.2..7.0));
                    prism.top = snap3(prism.base + rng.gen_range(0.3..0.6));
                }
                // A column that is no floor.
                2 => {
                    prism.base = g;
                    prism.top = snap3(g + rng.gen_range(3.0..14.0));
                }
                // A beam that is no floor, off the ground.
                4 => {
                    prism.base = snap3(g + rng.gen_range(2.5..6.0));
                    prism.top = snap3(prism.base + 0.4);
                }
                // A crown: sight only.
                _ => {
                    prism.flags = FLAG_SIGHT;
                    prism.base = snap3(g + 1.5);
                    prism.top = snap3(prism.base + rng.gen_range(2.0..6.0));
                    prism.sight_scale = 0.5;
                }
            }
            prisms.push(prism);
        }
        // Thin walls, a tenth of a metre through: what a fast hull's step
        // must not carry it across between two tests.
        let mut walls = Vec::new();
        for i in 0..6 {
            let x = snap3(rng.gen_range(-28.0..8.0));
            let z = snap3(rng.gen_range(-38.0..28.0));
            let long = snap3(rng.gen_range(6.0..10.0));
            let g = snap3(ground.ground(x, z));
            let mut wall = if i % 2 == 0 {
                Prism::rect(x, z, snap3(x + 0.1), snap3(z + long), 0.0, 1.0)
            } else {
                Prism::rect(x, z, snap3(x + long), snap3(z + 0.1), 0.0, 1.0)
            };
            wall.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            wall.base = g;
            wall.top = snap3(g + rng.gen_range(4.0..8.0));
            walls.push(prisms.len());
            prisms.push(wall);
        }
        // Low decks over sloping ground (the ramp, the trench's sides, the
        // bank): a hull that fits under the downhill end does not fit under
        // the uphill one.
        for i in 0..9 {
            let x = snap3(match i % 3 {
                0 => rng.gen_range(9.0..16.0),
                1 => rng.gen_range(-49.0..-34.0),
                _ => rng.gen_range(-61.0..-53.0),
            });
            let z = snap3(rng.gen_range(-38.0..32.0));
            let wide = snap3(rng.gen_range(3.0..5.0));
            let lowest = ground.ground(x, z).min(ground.ground(x + wide, z));
            let mut deck = Prism::rect(
                x,
                z,
                snap3(x + wide),
                snap3(z + rng.gen_range(3.0..6.0)),
                0.0,
                1.0,
            );
            deck.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            deck.base = snap3(lowest + rng.gen_range(2.9..4.5));
            deck.top = snap3(deck.base + 0.4);
            prisms.push(deck);
        }
        (prisms, walls)
    }

    /// The scenery the fixtures' answers are made on, and the kinds they are
    /// made for: the shipped three, the barge (long and tall) and the raft
    /// (wide).
    struct FixtureWorld {
        terrain: Terrain,
        prisms: Vec<Prism>,
        /// Which prisms are the thin walls.
        walls: Vec<usize>,
        kinds: Vec<VehicleKind>,
    }

    impl FixtureWorld {
        fn build() -> Self {
            let n = FIXTURE_CELLS + 1;
            let mut heights = Vec::with_capacity(n * n);
            for _ in 0..n {
                heights.extend_from_slice(&FIXTURE_PROFILE);
            }
            let (level, center, radius) = FIXTURE_WATER;
            let waters = crate::world::water::Waters::new(vec![crate::world::water::Water {
                name: "Fixture Mere".into(),
                center,
                level,
                radius,
            }])
            .expect("a valid water");
            let ground = Terrain::from_heights(
                FIXTURE_CELLS,
                FIXTURE_CELL,
                [0.0; 3],
                FIXTURE_FLOOR,
                heights,
            )
            .expect("a valid ground")
            .with_waters(std::sync::Arc::new(waters));
            let mut rng = rand::rngs::StdRng::seed_from_u64(0x5EA7_5AFE);
            let (prisms, walls) = fixture_prisms(&ground, &mut rng);
            let obstacles = Obstacles::from_prisms(&prisms).expect("valid prisms");
            let terrain = ground.with_obstacles(std::sync::Arc::new(obstacles));
            let mut kinds = kinds().to_vec();
            kinds.push(barge());
            kinds.push(raft());
            Self {
                terrain,
                prisms,
                walls,
                kinds,
            }
        }

        /// The scenery and the kinds as the file's first lines.
        fn describe(&self) -> String {
            use std::fmt::Write;
            let mut out = String::from(FIXTURE_HEADER);
            write!(
                out,
                "ground {FIXTURE_CELLS} {FIXTURE_CELL:?} {FIXTURE_FLOOR:?}"
            )
            .unwrap();
            for h in FIXTURE_PROFILE {
                write!(out, " {h:?}").unwrap();
            }
            out.push('\n');
            let (level, center, radius) = FIXTURE_WATER;
            writeln!(
                out,
                "water {:?} {:?} {:?} {:?}",
                level,
                center[0],
                center[1],
                radius * crate::world::water::WATER_REACH
            )
            .unwrap();
            for q in &self.prisms {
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
            for k in &self.kinds {
                write!(
                    out,
                    "kind {} {:?} {:?} {:?} {}",
                    k.id,
                    k.speed,
                    k.turn_rate,
                    k.top,
                    k.hull.len()
                )
                .unwrap();
                for c in &k.hull {
                    write!(out, " {:?} {:?} {:?}", c.x, c.z, c.r).unwrap();
                }
                out.push('\n');
            }
            out
        }

        fn kind(&self, id: &str) -> &VehicleKind {
            self.kinds
                .iter()
                .find(|k| k.id == id)
                .unwrap_or_else(|| panic!("the fixtures name a kind they do not hold: {id}"))
        }
    }

    /// Whether two poses are the same answer.
    fn same_pose(a: Pose, b: Pose) -> bool {
        a.pos.distance_to(b.pos) <= FIXTURE_NEAR
            && wrap_angle(a.yaw - b.yaw).abs() <= 2.0 * FIXTURE_NEAR
    }

    /// The step's answers on a fixed set of cases, as the text the client's
    /// `tools/check_vehicle_step.gd` replays through `scripts/vehicle_step.gd`.
    /// Only cases whose answer does not hang on the last bit are kept: each
    /// is asked again from a start nudged a little each way, and dropped
    /// unless every answer agrees. Half of them at least are steps the world
    /// had a say in (stopped, slid, held to a floor or a ceiling, turned
    /// short).
    fn step_fixtures(w: &FixtureWorld) -> String {
        use std::f32::consts::PI;
        use std::fmt::Write;
        let t = &w.terrain;
        let map = t.flight_map();
        // Every hull stays over flyable cells wherever a case can take it:
        // the client has no flight map to hold one at.
        let mut x = -FIXTURE_HALF_X - 6.0;
        while x <= FIXTURE_HALF_X + 6.0 {
            let mut z = -FIXTURE_HALF_Z - 6.0;
            while z <= FIXTURE_HALF_Z + 6.0 {
                assert!(
                    map.flyable(x, z),
                    "the fixtures' ground is not flyable at {x}, {z}"
                );
                z += 2.5;
            }
            x += 2.5;
        }
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x0A1B_5EA7);
        let mut out = w.describe();
        const NUDGE: f32 = 0.000_05;
        const TURN_NUDGE: f32 = 0.000_1;
        let off_ground = |q: &Prism| q.base > t.ground(q.corners[0].x, q.corners[0].z) + 1.0;
        // What hangs over the ground (decks, beams), the boxes among them,
        // and the boxes a hull can come down onto.
        let decks: Vec<&Prism> = w
            .prisms
            .iter()
            .filter(|q| q.flags & FLAG_WALK != 0 && off_ground(q))
            .collect();
        let box_decks: Vec<&Prism> = decks
            .iter()
            .copied()
            .filter(|q| q.corners.len() == 4)
            .collect();
        let floors: Vec<&Prism> = w
            .prisms
            .iter()
            .filter(|q| q.flags & FLAG_STAND != 0 && q.corners.len() == 4)
            .collect();
        let middle = |q: &Prism| {
            let n = q.corners.len() as f32;
            (
                q.corners.iter().map(|c| c.x).sum::<f32>() / n,
                q.corners.iter().map(|c| c.z).sum::<f32>() / n,
            )
        };
        // A box's least and greatest corner.
        let span_of = |q: &Prism| {
            (
                q.corners[0].x,
                q.corners[0].z,
                q.corners[2].x,
                q.corners[2].z,
            )
        };
        let pose_at = |x: f32, y: f32, z: f32, yaw: f32| Pose {
            pos: V(x, y, z),
            yaw,
        };

        let mut steps = 0;
        let mut tries = 0;
        while steps < FIXTURE_STEPS {
            tries += 1;
            assert!(
                tries < 400_000,
                "the step fixtures do not fill ({steps} kept)"
            );
            let k = &w.kinds[tries % w.kinds.len()];
            let yaw: f32 = if rng.gen_bool(0.15) {
                [0.0, PI / 2.0, -PI / 2.0, -PI][rng.gen_range(0..4)]
            } else {
                rng.gen_range(-PI..PI)
            };
            // The floor under the hull with nothing but the ground and the
            // water counted, and with every top under it counted.
            let low_at = |x: f32, z: f32| hull_floor(t, k, pose_at(x, -100.0, z, yaw));
            let high_at = |x: f32, z: f32| hull_floor(t, k, pose_at(x, 500.0, z, yaw));
            // One circle of the hull, and where it is from the hull's middle:
            // the scenarios that put a circle somewhere put this one.
            let circle = k.hull[rng.gen_range(0..k.hull.len())];
            let (ox, oz) = pose_at(0.0, 0.0, 0.0, yaw).to_world(circle.x, circle.z);
            // Where, and for the scenarios that say so how high, which way,
            // or at what.
            type Start = (f32, f32, Option<f32>, Option<Vec3f>, Option<(f32, f32)>);
            let (x, z, y, dir, aim): Start = match rng.gen_range(0..20) {
                // At a cliff's foot, low, mostly flying at it.
                12 => {
                    let (foot, toward) = if rng.gen_bool(0.5) {
                        (30.0, 1.0)
                    } else {
                        (55.0, -1.0)
                    };
                    let x = foot - toward * rng.gen_range(-0.3..1.8f32);
                    let z = rng.gen_range(-38.0..38.0f32);
                    let over = if rng.gen_bool(0.5) {
                        0.0
                    } else {
                        rng.gen_range(0.0..2.5f32)
                    };
                    let at = (x + toward * 10.0, z + rng.gen_range(-3.0..3.0f32));
                    (x, z, Some(low_at(x, z) + over), None, Some(at))
                }
                // On the bank, at rest or just over it, mostly flying up it.
                13 => {
                    let x = rng.gen_range(-60.5..-49.5f32);
                    let z = rng.gen_range(-38.0..38.0f32);
                    let over = if rng.gen_bool(0.5) {
                        0.0
                    } else {
                        rng.gen_range(0.0..0.5f32)
                    };
                    let at = (-55.0, z + rng.gen_range(-2.0..2.0f32));
                    (x, z, Some(low_at(x, z) + over), None, Some(at))
                }
                // A circle over a floor's corner, which none of the points
                // its floor is read at is over, coming down.
                14 => {
                    let q = floors[rng.gen_range(0..floors.len())];
                    let j = rng.gen_range(0..4);
                    let (sx, sz) = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)][j];
                    let a = circle.r * rng.gen_range(0.38..0.62f32);
                    let x = q.corners[j].x + sx * a - ox;
                    let z = q.corners[j].z + sz * a - oz;
                    let dir = if rng.gen_bool(0.6) {
                        V(0.0, -1.0, 0.0)
                    } else {
                        V(rng.gen_range(-0.3..0.3), -0.9, rng.gen_range(-0.3..0.3))
                    };
                    let y = q.top + rng.gen_range(0.02..0.6f32);
                    (x, z, Some(y), Some(dir), None)
                }
                // Straight at a thin wall from just short of it.
                15 => {
                    let (x0, z0, x1, z1) =
                        span_of(&w.prisms[w.walls[rng.gen_range(0..w.walls.len())]]);
                    let gap = circle.r + rng.gen_range(0.005..0.25f32);
                    let near_side = rng.gen_bool(0.5);
                    let (cx, cz, dir) = if x1 - x0 < 0.2 {
                        let cz = rng.gen_range(z0 + 2.0..z1 - 2.0);
                        if near_side {
                            (x0 - gap, cz, V(1.0, 0.0, 0.0))
                        } else {
                            (x1 + gap, cz, V(-1.0, 0.0, 0.0))
                        }
                    } else {
                        let cx = rng.gen_range(x0 + 2.0..x1 - 2.0);
                        if near_side {
                            (cx, z0 - gap, V(0.0, 0.0, 1.0))
                        } else {
                            (cx, z1 + gap, V(0.0, 0.0, -1.0))
                        }
                    };
                    let (x, z) = (cx - ox, cz - oz);
                    let y = low_at(x, z) + rng.gen_range(0.0..1.0f32);
                    (x, z, Some(y), Some(dir), None)
                }
                // Head-high at a deck or a beam: the hull's first two metres
                // pass under it and its top does not.
                16 => {
                    let q = box_decks[rng.gen_range(0..box_decks.len())];
                    let (x0, z0, x1, z1) = span_of(q);
                    let gap = circle.r + rng.gen_range(0.05..0.6f32);
                    let (cx, cz, dir) = match rng.gen_range(0..4) {
                        0 => (x0 - gap, rng.gen_range(z0..z1), V(1.0, 0.0, 0.0)),
                        1 => (x1 + gap, rng.gen_range(z0..z1), V(-1.0, 0.0, 0.0)),
                        2 => (rng.gen_range(x0..x1), z0 - gap, V(0.0, 0.0, 1.0)),
                        _ => (rng.gen_range(x0..x1), z1 + gap, V(0.0, 0.0, -1.0)),
                    };
                    let y = q.base - rng.gen_range(2.05..k.top - 0.05);
                    (cx - ox, cz - oz, Some(y), Some(dir), None)
                }
                // Under a deck, up by its underside.
                17 => {
                    let q = decks[rng.gen_range(0..decks.len())];
                    let (mx, mz) = middle(q);
                    let x = mx + rng.gen_range(-1.0..1.0f32);
                    let z = mz + rng.gen_range(-1.0..1.0f32);
                    let floor = low_at(x, z);
                    let under = q.base - k.top - CEILING_GAP;
                    if under <= floor {
                        continue;
                    }
                    let y = (under - rng.gen_range(0.0..1.5f32)).max(floor);
                    (x, z, Some(y), None, None)
                }
                // By the cliffs and the ramp.
                8 | 9 => (
                    rng.gen_range(8.0..60.0),
                    rng.gen_range(-38.0..38.0),
                    None,
                    None,
                    None,
                ),
                // Anywhere.
                10 | 11 => (
                    rng.gen_range(-58.0..58.0),
                    rng.gen_range(-38.0..38.0),
                    None,
                    None,
                    None,
                ),
                // By a solid.
                _ => {
                    let q = &w.prisms[rng.gen_range(0..w.prisms.len())];
                    let c = q.corners[rng.gen_range(0..q.corners.len())];
                    (
                        c.x + rng.gen_range(-4.0..4.0f32),
                        c.z + rng.gen_range(-4.0..4.0f32),
                        None,
                        None,
                        Some(middle(q)),
                    )
                }
            };
            if !(x.abs() <= FIXTURE_HALF_X && z.abs() <= FIXTURE_HALF_Z) {
                continue;
            }
            // How high, where the scenario did not say: at rest on the
            // ground or the water, at rest on the highest top under it, low,
            // in the middle air, or up by its ceiling.
            let y: f32 = match y {
                Some(y) => y,
                None => {
                    let (low, high) = (low_at(x, z), high_at(x, z));
                    match rng.gen_range(0..9) {
                        0 | 1 => low,
                        2 => high,
                        3..=5 => {
                            (if rng.gen_bool(0.5) { low } else { high }) + rng.gen_range(0.02..3.0)
                        }
                        6 | 7 => high + rng.gen_range(3.0..25.0),
                        _ => high + rng.gen_range(105.0..124.0),
                    }
                }
            };
            let from = pose_at(x, y, z, yaw);
            if !air_pose_ok(t, k, from) {
                continue;
            }
            // Which way, where the scenario did not say: nowhere, straight up
            // or down, along an axis, across the ground, at what it is by, or
            // any way at all; now and then longer than a direction may be.
            let unit2 = |dx: f32, dz: f32| {
                let len = (dx * dx + dz * dz).sqrt();
                (len > 0.05).then(|| (dx / len, dz / len))
            };
            let any2 = (rng.gen_range(-1.0..1.0f32), rng.gen_range(-1.0..1.0f32));
            let lift: f32 = [0.0, 0.0, 0.5, -0.5, 1.0, -1.0][rng.gen_range(0..6)];
            let part: f32 = if rng.gen_bool(0.25) {
                rng.gen_range(0.2..1.0)
            } else {
                1.0
            };
            let pick = rng.gen_range(0..20);
            let mut dir = match (dir, aim) {
                (Some(dir), _) => dir,
                (None, Some(at)) if pick >= 8 => match unit2(at.0 - x, at.1 - z) {
                    Some((dx, dz)) => V(dx * part, lift, dz * part).clamp_length(1.0),
                    None => continue,
                },
                _ => match pick % 12 {
                    0 => Vec3f::ZERO,
                    1 => V(0.0, 1.0, 0.0),
                    2 => V(0.0, -1.0, 0.0),
                    3 => V(part, 0.0, 0.0),
                    4 => V(-part, 0.0, 0.0),
                    5 => V(0.0, 0.0, part),
                    6 => V(0.0, 0.0, -part),
                    7..=9 => match unit2(any2.0, any2.1) {
                        Some((dx, dz)) => V(dx * part, 0.0, dz * part),
                        None => continue,
                    },
                    _ => V(any2.0, rng.gen_range(-1.0..1.0), any2.1).clamp_length(1.0),
                },
            };
            if rng.gen_bool(0.05) {
                dir = V(dir.x * 1.7, dir.y * 1.7, dir.z * 1.7);
            }
            let want_yaw = if rng.gen_bool(0.4) {
                yaw
            } else {
                wrap_angle(yaw + rng.gen_range(-PI..PI))
            };
            let answer = step_air(t, k, from, dir, want_yaw, DT);
            // Steady: the same answer from a start a hair off each way. (A
            // hull at rest is not nudged up or down: resting on a top exactly
            // is the case, and a hair lower is inside the solid.)
            let at_rest = y - hull_floor(t, k, from) < 0.01;
            let mut nudges = vec![
                (NUDGE, 0.0, 0.0, 0.0),
                (-NUDGE, 0.0, 0.0, 0.0),
                (0.0, 0.0, NUDGE, 0.0),
                (0.0, 0.0, -NUDGE, 0.0),
                (0.0, 0.0, 0.0, TURN_NUDGE),
                (0.0, 0.0, 0.0, -TURN_NUDGE),
            ];
            if !at_rest {
                nudges.push((0.0, NUDGE, 0.0, 0.0));
                nudges.push((0.0, -NUDGE, 0.0, 0.0));
            }
            let steady = nudges.iter().all(|&(nx, ny, nz, nyaw)| {
                let near = pose_at(x + nx, y + ny, z + nz, yaw + nyaw);
                let got = step_air(t, k, near, dir, want_yaw, DT);
                got.pos.distance_to(answer.pos) <= 2.0 * FIXTURE_NEAR
                    && wrap_angle(got.yaw - answer.yaw).abs() <= 2.0 * FIXTURE_NEAR
            });
            // Plain: the whole move and the whole turn, nothing in the way.
            let reach = k.speed * DT;
            let whole = dir.clamp_length(1.0);
            let turn = wrap_angle(want_yaw - yaw).clamp(-k.turn_rate * DT, k.turn_rate * DT);
            let plain = same_pose(
                answer,
                pose_at(
                    x + whole.x * reach,
                    y + whole.y * reach,
                    z + whole.z * reach,
                    wrap_angle(yaw + turn),
                ),
            );
            if !steady || (plain && steps % 2 == 0) {
                continue;
            }
            writeln!(
                out,
                "step {} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} -> {:?} {:?} {:?} {:?}",
                k.id,
                x,
                y,
                z,
                yaw,
                dir.x,
                dir.y,
                dir.z,
                want_yaw,
                answer.pos.x,
                answer.pos.y,
                answer.pos.z,
                answer.yaw
            )
            .unwrap();
            steps += 1;
        }

        let mut floors = 0;
        let mut tries = 0;
        while floors < FIXTURE_FLOORS {
            tries += 1;
            assert!(
                tries < 100_000,
                "the floor fixtures do not fill ({floors} kept)"
            );
            let k = &w.kinds[tries % w.kinds.len()];
            let (x, z): (f32, f32) = if rng.gen_bool(0.6) {
                let q = &w.prisms[rng.gen_range(0..w.prisms.len())];
                let c = q.corners[rng.gen_range(0..q.corners.len())];
                (
                    (c.x + rng.gen_range(-3.0..3.0f32)).clamp(-FIXTURE_HALF_X, FIXTURE_HALF_X),
                    (c.z + rng.gen_range(-3.0..3.0f32)).clamp(-FIXTURE_HALF_Z, FIXTURE_HALF_Z),
                )
            } else {
                (rng.gen_range(-58.0..58.0), rng.gen_range(-38.0..38.0))
            };
            let yaw: f32 = rng.gen_range(-PI..PI);
            let y: f32 = match rng.gen_range(0..4) {
                0 => -100.0,
                1 => 500.0,
                _ => snap3(t.ground(x, z) + rng.gen_range(0.0..12.0)),
            };
            let floor = hull_floor(t, k, pose_at(x, y, z, yaw));
            let steady = [
                (NUDGE, 0.0, 0.0),
                (-NUDGE, 0.0, 0.0),
                (0.0, NUDGE, 0.0),
                (0.0, -NUDGE, 0.0),
                (0.0, 0.0, TURN_NUDGE),
                (0.0, 0.0, -TURN_NUDGE),
            ]
            .iter()
            .all(|&(nx, nz, nyaw)| {
                (hull_floor(t, k, pose_at(x + nx, y, z + nz, yaw + nyaw)) - floor).abs()
                    <= FIXTURE_NEAR
            });
            // Half of them at least over something other than bare ground
            // under the hull's middle.
            let bare = (floor - t.ground(x, z)).abs() <= FIXTURE_NEAR;
            if !steady || (bare && floors % 2 == 0) {
                continue;
            }
            writeln!(out, "floor {} {x:?} {y:?} {z:?} {yaw:?} -> {floor:?}", k.id).unwrap();
            floors += 1;
        }
        out
    }

    /// `data/vehicle_step_fixtures.txt` holds what the step answers. The
    /// client's check replays the file through its own copy of the step
    /// (`scripts/vehicle_step.gd`), so a change to the step on one side alone
    /// fails here or there. Here every held answer is asked again and must be
    /// what the step answers now (to `FIXTURE_NEAR`: the file is compared by
    /// what it says, not byte for byte, since a sine's last bit differs from
    /// one build to another), over the scenery the file itself describes.
    /// After a deliberate change, run once with PD_WRITE_FIXTURES=1 and
    /// commit the file.
    #[test]
    fn the_step_fixtures_are_current() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/data/vehicle_step_fixtures.txt"
        );
        let w = FixtureWorld::build();
        if std::env::var("PD_WRITE_FIXTURES").as_deref() == Ok("1") {
            std::fs::write(path, step_fixtures(&w)).unwrap();
        }
        let held = std::fs::read_to_string(path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        const STALE: &str = "data/vehicle_step_fixtures.txt is not what the step answers now; \
             if the step was changed on purpose, rerun with PD_WRITE_FIXTURES=1, \
             commit the file, and make the same change in the client's \
             scripts/vehicle_step.gd";
        let is_case = |l: &str| l.starts_with("step ") || l.starts_with("floor ");
        let scenery: String = held
            .lines()
            .filter(|l| !is_case(l))
            .map(|l| format!("{l}\n"))
            .collect();
        assert!(
            scenery == w.describe(),
            "the scenery in the file is not the fixtures' scenery. {STALE}"
        );
        let num = |s: &str| -> f32 {
            s.parse()
                .unwrap_or_else(|_| panic!("the fixtures hold {s:?} where a number goes"))
        };
        let t = &w.terrain;
        let (mut steps, mut floors) = (0, 0);
        for line in held.lines().filter(|l| is_case(l)) {
            let f: Vec<&str> = line.split_whitespace().collect();
            let k = w.kind(f[1]);
            let from = Pose {
                pos: V(num(f[2]), num(f[3]), num(f[4])),
                yaw: num(f[5]),
            };
            if f[0] == "step" {
                assert!(
                    f.len() == 15 && f[10] == "->",
                    "a step line reads wrong: {line}"
                );
                let dir = V(num(f[6]), num(f[7]), num(f[8]));
                let got = step_air(t, k, from, dir, num(f[9]), DT);
                let held = Pose {
                    pos: V(num(f[11]), num(f[12]), num(f[13])),
                    yaw: num(f[14]),
                };
                assert!(
                    same_pose(got, held),
                    "{line}\n  the step answers {got:?}. {STALE}"
                );
                steps += 1;
            } else {
                assert!(
                    f.len() == 8 && f[6] == "->",
                    "a floor line reads wrong: {line}"
                );
                let got = hull_floor(t, k, from);
                assert!(
                    (got - num(f[7])).abs() <= FIXTURE_NEAR,
                    "{line}\n  the floor is {got}. {STALE}"
                );
                floors += 1;
            }
        }
        assert_eq!(
            (steps, floors),
            (FIXTURE_STEPS, FIXTURE_FLOORS),
            "the file holds too few cases. {STALE}"
        );
    }
}
