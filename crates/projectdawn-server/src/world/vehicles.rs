//! Vehicles (the client repo's docs/design/vehicles.md, slices 1a to 1c):
//! things with seats, and some with a deck, that carry players. This module
//! is the data and the pure rules: the kinds table (`data/vehicles.toml`) and
//! its load checks, a vehicle's pose (where its hull circles, its seats and
//! everything on its deck are in the world), the step a vehicle takes in a
//! tick (`step_air` through the air, `step_water` on the water), and where a
//! body may be set down. `decks.rs` is the deck and the walk on it;
//! `tick/vehicles.rs` holds the vehicles themselves and runs them.
//!
//! A vehicle is the server's. Its speed is its kind's, its position and
//! heading are worked out here from the driver's Move (a direction and a
//! facing, nothing more), and a passenger is where their seat is or where the
//! walk on the deck has taken them. Nothing a client sends is a position.
//!
//! Only the hull meets the world: a few circles in the vehicle's own frame,
//! each as tall as the kind's `top`. A step moves all of them together or
//! none of them, so a hull never comes apart on a wall.
//!
//! A boat's hull lies on one stretch of water: every point it is read at
//! over water a swimmer reaches from the town, at least the kind's draft
//! deep, the levels under all of them within a hand of each other
//! (`water_under`). So a boat is held by the shallows, by a bank, by the
//! head of a rapid and by the lip of a fall, and it never leaves the water.
//!
//! The vehicle's frame is Godot's: -z ahead, +x to its right, turned about
//! the vertical by `yaw` exactly as a body's `rotation.y` turns it.

use super::connection::Vec3f;
use super::decks::{Deck, RawDeck};
use super::obstacles::{Span, BODY_HEIGHT, BODY_RADIUS, P2};
use super::terrain::Terrain;
use super::{aoi, FLY_CEILING, TICK_DT, VEHICLE_LAND_HEIGHT, VEHICLE_MAX_HEIGHT};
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
/// The most a kind may carry, in its seats and on its deck together. Far
/// under the server's 64 connections (`MAX_CLIENTS`); raised only on measured
/// cost (the design's section 4).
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
/// How deep a boat's hull may sit, m: every water kind's `draft` is in here.
pub const MIN_DRAFT: f32 = 0.1;
pub const MAX_DRAFT: f32 = 3.0;
/// How far the water's level under any part of a boat's hull may be from the
/// level under its middle, m, over and above what a navigable surface falls
/// in between (`BOAT_MAX_GRADE`). Where two waters of different levels meet,
/// and at the inside of a river's bend (where the nearest point of its line
/// jumps), the surface steps: a small step is ridden over, and a hull never
/// lies across a large one.
pub const WATER_LEVEL_TOLERANCE: f32 = 0.3;
/// The steepest water a boat lies on, metres the surface falls for each
/// metre along: the gentle reaches of a river are rowed (the zone's fall
/// three in a hundred at most) and a rapid, a chute or a fall is a wall to a
/// boat from above and from below, whichever way the boat is turned. A
/// swimmer rides them down; a boat is put away and carried round.
pub const BOAT_MAX_GRADE: f32 = 0.05;
/// A height a boat's base is held to its water within, m (float rounding).
const WATERLINE_SLACK: f32 = 1e-3;

/// What a vehicle moves through. Carts come with their slice; a table that
/// names one before then does not load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Medium {
    Air,
    Water,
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
#[derive(Debug, Clone)]
pub struct VehicleKind {
    pub id: String,
    pub name: String,
    pub medium: Medium,
    pub speed: f32,
    pub turn_rate: f32,
    pub top: f32,
    /// How far under the water's surface a boat's base rides, m; 0 for
    /// anything that is not a boat.
    pub draft: f32,
    pub boarding_reach: f32,
    pub park_secs: u32,
    pub hull: Vec<HullCircle>,
    pub seats: Vec<Seat>,
    /// The deck the people aboard walk about on, for a kind that has one
    /// (`world/decks.rs`).
    pub deck: Option<Deck>,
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
    #[serde(default)]
    draft: f32,
    boarding_reach: f32,
    park_secs: u32,
    hull: Vec<[f32; 3]>,
    seats: Vec<[f32; 3]>,
    #[serde(default)]
    deck: Option<RawDeck>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VehiclesFile {
    vehicle: Vec<RawKind>,
}

impl VehicleKind {
    /// How many it carries at once: its deck's number, or a body a seat.
    pub fn capacity(&self) -> usize {
        self.deck.as_ref().map_or(self.seats.len(), |d| d.capacity)
    }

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
    /// and its turn together, and for a boat the fastest current carrying it.
    pub fn max_travel_per_tick(&self) -> f32 {
        let dt = TICK_DT.as_secs_f32();
        let carried = match self.medium {
            Medium::Air => 0.0,
            Medium::Water => super::water::MAX_CURRENT,
        };
        (self.speed + carried) * dt + self.max_offset() * self.turn_rate * dt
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
        match self.medium {
            // Only a boat sits in anything.
            Medium::Air if self.draft != 0.0 => {
                return Err(format!(
                    "{id}: draft {} on a vehicle that is not a boat",
                    self.draft
                ));
            }
            Medium::Air => {}
            Medium::Water => {
                within("draft", self.draft, MIN_DRAFT, MAX_DRAFT)?;
                // Nobody sits under the water: a seat is no lower than the
                // waterline (the base rides `draft` under the surface).
                if let Some(n) = self.seats.iter().position(|s| s.y < self.draft) {
                    return Err(format!("{id}: seat {n} is under the waterline"));
                }
            }
        }
        if let Some(deck) = &self.deck {
            deck.check(&self.hull, &self.seats, self.top, self.draft)
                .map_err(|e| format!("{id}: {e}"))?;
        }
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
        let deck = match &raw.deck {
            Some(deck) => Some(Deck::build(deck).map_err(|e| format!("{}: {e}", raw.id))?),
            None => None,
        };
        let kind = VehicleKind {
            id: raw.id,
            name: raw.name,
            medium: raw.medium,
            speed: raw.speed,
            turn_rate: raw.turn_rate,
            top: raw.top,
            draft: raw.draft,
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
            deck,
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

    /// A point of the world's ground plane, in the vehicle's frame.
    pub fn to_local(&self, x: f32, z: f32) -> P2 {
        let (sin, cos) = self.yaw.sin_cos();
        let (dx, dz) = (x - self.pos.x, z - self.pos.z);
        P2::new(dx * cos - dz * sin, dx * sin + dz * cos)
    }

    /// Where a point of the vehicle's frame (a seat, a body on the deck) is.
    pub fn place(&self, local: Vec3f) -> Vec3f {
        let (x, z) = self.to_world(local.x, local.z);
        Vec3f {
            x,
            y: self.pos.y + local.y,
            z,
        }
    }

    /// Where a body in `seat` is.
    pub fn seat(&self, seat: &Seat) -> Vec3f {
        self.place(Vec3f {
            x: seat.x,
            y: seat.y,
            z: seat.z,
        })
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

/// No nearer the floor under its hull than this, an air vehicle is on it.
const AT_REST: f32 = 1e-3;

/// Where an air vehicle nobody flies comes to rest, when it does: straight
/// down onto the floor under its hull, from no higher than a vehicle lands
/// from (`VEHICLE_LAND_HEIGHT`) and when its hull may be there. Higher, it
/// hangs where it was left (a driver who gets up to walk the deck drops
/// nobody out of the sky), and so it does over a thing its hull cannot come
/// down onto. A boat lies where it is.
///
/// One rule for every way a helm empties. (Only a driver who stepped
/// straight down from the helm used to settle it: one who took another seat
/// or the deck first, and got off from there, left the vehicle hanging up
/// to three metres up for as long as it stands empty, out of reach of some
/// who would board it; the review of 2026-12-22.)
pub fn rest_pose(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> Option<Pose> {
    if kind.medium != Medium::Air {
        return None;
    }
    let floor = hull_floor(terrain, kind, pose);
    let over = pose.pos.y - floor;
    // (Keep-only-when-low: a height that is no number is not.)
    if !(over > AT_REST && over <= VEHICLE_LAND_HEIGHT) {
        return None;
    }
    let rest = Pose {
        pos: Vec3f {
            y: floor,
            ..pose.pos
        },
        ..pose
    };
    air_pose_ok(terrain, kind, rest).then_some(rest)
}

/// The floor at a point with nothing that stands on the ground counted: the
/// ground or, over water, the surface (an air vehicle skims a lake). No hull
/// is ever under it; a top over a hull's base is a solid in its way, which
/// the solids answer for.
fn open_floor(terrain: &Terrain, x: f32, z: f32) -> f32 {
    let ground = terrain.ground(x, z);
    terrain
        .water_level(x, z)
        .map_or(ground, |level| ground.max(level))
}

/// A piece of a step, at the height the step began at: every hull circle
/// over flyable cells, the ground and the water under it no higher than the
/// hull can climb this tick (a cliff is climbed by climbing, not by flying
/// into it, and so is the wall where a lower water meets a higher one: the
/// long soak's find of 2026-12-15, a hull skimming a tarn lifted onto the
/// lake round it in one tick, however high the wall), and no solid in the
/// hull.
fn passable(terrain: &Terrain, kind: &VehicleKind, pose: Pose, reach: f32) -> bool {
    let map = terrain.flight_map();
    let obstacles = terrain.obstacles();
    kind.hull.iter().all(|c| {
        let (x, z) = pose.to_world(c.x, c.z);
        map.flyable(x, z)
            && samples(x, z, c.r)
                .iter()
                .all(|&(sx, sz)| open_floor(terrain, sx, sz) <= pose.pos.y + reach + RISE_SLACK)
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
///   cells, and ground or water that stands more than a tick's reach over
///   it is a wall.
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

/// The level of water a boat of `kind` may lie on at (x, z), or `None`:
/// water the flight map counts as landable (water a swimmer reaches from the
/// town, so no boat is ever on a pond past the zone's edge), at least the
/// kind's draft deep, its surface falling no more steeply than
/// `BOAT_MAX_GRADE`.
fn navigable(terrain: &Terrain, kind: &VehicleKind, x: f32, z: f32) -> Option<f32> {
    let level = terrain.water_level(x, z)?;
    // Keep-only-when-deep-and-gentle: a number that is none is no water.
    (terrain.flight_map().landable(x, z)
        && level - terrain.ground(x, z) >= kind.draft
        && terrain.water_grade(x, z) <= BOAT_MAX_GRADE)
        .then_some(level)
}

/// The water a boat's hull lies on at `pose` (whose height is not read),
/// when all of it does: the level under its middle. Every point the hull is
/// read at (its middle, and the middle and four rim points of each of its
/// circles) is over navigable water, and the level under each is the level
/// under the middle, give or take `WATER_LEVEL_TOLERANCE` and the most a
/// navigable surface falls over the distance between them: a hull never
/// lies across a step in the water.
pub fn water_under(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> Option<f32> {
    if !(pose.pos.x.is_finite() && pose.pos.z.is_finite() && pose.yaw.is_finite()) {
        return None;
    }
    let middle = navigable(terrain, kind, pose.pos.x, pose.pos.z)?;
    for c in &kind.hull {
        let (x, z) = pose.to_world(c.x, c.z);
        for (sx, sz) in samples(x, z, c.r) {
            let level = navigable(terrain, kind, sx, sz)?;
            let far = ((sx - pose.pos.x).powi(2) + (sz - pose.pos.z).powi(2)).sqrt();
            // Keep-only-when-near: a level that is no number is no water.
            if !((level - middle).abs() <= WATER_LEVEL_TOLERANCE + BOAT_MAX_GRADE * far) {
                return None;
            }
        }
    }
    Some(middle)
}

/// Where a boat rides at `pose`'s place and heading, when it may be there:
/// the whole hull on one stretch of water (`water_under`), its base the
/// kind's draft under the surface, no solid in it from its base to its top
/// (a pier, a rock that breaks the surface, a bridge it does not fit under),
/// and none in the way of a swimmer at the surface there either: a boat goes
/// nowhere a swimmer could not, so a solid whose top lies between a
/// swimmer's feet (`FLOAT_DRAFT` under the surface) and the hull's base is a
/// wall to a boat as it is to the swimmer (rule A14: else a boat crosses a
/// sunken wall into water no swimmer reaches, and nobody aboard could climb
/// out over it).
pub fn afloat_at(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> Option<Pose> {
    let level = water_under(terrain, kind, pose)?;
    let riding = pose.at_height(level - kind.draft);
    (hull_clear_of_solids(terrain, kind, riding)
        && clear_for_a_swimmer(terrain, kind, riding, level))
    .then_some(riding)
}

/// Whether nothing a swimmer at the surface meets (`Span::in_air` from its
/// feet, `FLOAT_DRAFT` under `level`, as the swimming step asks) stands in
/// any of the hull's circles at `pose`.
fn clear_for_a_swimmer(terrain: &Terrain, kind: &VehicleKind, pose: Pose, level: f32) -> bool {
    let obstacles = terrain.obstacles();
    let swimmer = Span::in_air(level - crate::world::water::FLOAT_DRAFT);
    kind.hull.iter().all(|c| {
        let (x, z) = pose.to_world(c.x, c.z);
        obstacles.is_free_at(P2::new(x, z), c.r, swimmer)
    })
}

/// Whether a boat may be at `pose`: afloat there (`afloat_at`), at the
/// height its water puts it. What a summon asks of the berth, and what the
/// soak holds every boat to after every step.
pub fn water_pose_ok(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> bool {
    pose.pos.y.is_finite()
        && afloat_at(terrain, kind, pose)
            .is_some_and(|riding| (riding.pos.y - pose.pos.y).abs() <= WATERLINE_SLACK)
}

/// One candidate of a boat's step: the hull moved by `(dx, dz)` and turned
/// by `turn` from `from`. `None` when at any piece of the way, or where it
/// ends, the hull would not be afloat (`afloat_at`): off the water, into the
/// shallows, across the head of a rapid, into a solid. `None` too when any
/// piece rides a step in the water from the piece before it (the first:
/// from where the hull began, which rides its draft under its own water):
/// the points a hull is read at leave room between two pieces for a wall of
/// water to stand unseen, when a small hull is rowed at one slantwise.
fn try_water_pose(
    terrain: &Terrain,
    kind: &VehicleKind,
    from: Pose,
    (dx, dz): (f32, f32),
    turn: f32,
) -> Option<Pose> {
    let flat = (dx * dx + dz * dz).sqrt();
    let travel = flat + kind.max_offset() * turn.abs();
    let pieces =
        ((travel / (SWEEP_PIECE * kind.min_radius())).ceil() as usize).clamp(1, MAX_SWEEP_PIECES);
    let most = WATER_LEVEL_TOLERANCE + BOAT_MAX_GRADE * (flat / pieces as f32);
    let mut riding = from;
    for k in 1..=pieces {
        // The last piece is where the step ends (its share is exactly 1).
        let f = k as f32 / pieces as f32;
        let piece = Pose {
            pos: Vec3f {
                x: from.pos.x + dx * f,
                y: from.pos.y,
                z: from.pos.z + dz * f,
            },
            yaw: wrap_angle(from.yaw + turn * f),
        };
        let next = afloat_at(terrain, kind, piece)?;
        // Keep-only-when-near: a height that is no number is no water.
        if !((next.pos.y - riding.pos.y).abs() <= most) {
            return None;
        }
        riding = next;
    }
    Some(riding)
}

/// One tick of a boat (the design's section 3.4): from `from`, along `dir`
/// (the driver's direction in the world, its length at most 1; a boat has no
/// up or down, so the vertical is not read) at the kind's speed, its heading
/// following `want_yaw` (the driver's facing) at the kind's turn rate, and
/// carried by the river's current where it floats (read under its middle,
/// as a swimmer's is read where the swimmer is).
///
/// The hull moves whole or not at all, by the order `step_air` tries: the
/// move and the turn together, the move along x alone and along z alone (so
/// a hull slides along a bank instead of stopping dead), the turn in place,
/// then the same moves without the turn, then it holds. Wherever it ends it
/// rides at the level of the water under its middle, its base the kind's
/// draft under the surface.
pub fn step_water(
    terrain: &Terrain,
    kind: &VehicleKind,
    from: Pose,
    dir: Vec3f,
    want_yaw: f32,
    dt: f32,
) -> Pose {
    let dir = if dir.x.is_finite() && dir.z.is_finite() {
        Vec3f {
            x: dir.x,
            y: 0.0,
            z: dir.z,
        }
        .clamp_length(1.0)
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
    let (cx, cz) = terrain.current(from.pos.x, from.pos.z);
    let (mx, mz) = (dir.x * reach + cx * dt, dir.z * reach + cz * dt);
    let moves = [(mx, mz), (mx, 0.0), (0.0, mz), (0.0, 0.0)];
    let turns = [turn, 0.0];
    let turns = if turn != 0.0 && kind.turn_sweeps() {
        &turns[..]
    } else {
        &turns[..1]
    };
    for &t in turns {
        for (i, &m) in moves.iter().enumerate() {
            if moves[..i].contains(&m) {
                continue;
            }
            if let Some(pose) = try_water_pose(terrain, kind, from, m, t) {
                return pose;
            }
        }
    }
    from
}

/// One tick of a vehicle of any kind: the step its medium takes.
pub fn step(
    terrain: &Terrain,
    kind: &VehicleKind,
    from: Pose,
    dir: Vec3f,
    want_yaw: f32,
    dt: f32,
) -> Pose {
    match kind.medium {
        Medium::Air => step_air(terrain, kind, from, dir, want_yaw, dt),
        Medium::Water => step_water(terrain, kind, from, dir, want_yaw, dt),
    }
}

/// Whether a vehicle of this kind may be at `pose`: the rule of its medium
/// (`air_pose_ok`, `water_pose_ok`).
pub fn pose_ok(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> bool {
    match kind.medium {
        Medium::Air => air_pose_ok(terrain, kind, pose),
        Medium::Water => water_pose_ok(terrain, kind, pose),
    }
}

/// Where a body over `(x, z)` may be set down, when it may: landable ground
/// (`FlightMap::landable`, ground a foot reaches from the town), dry, bare
/// (no top of a standable solid over any part of the body there,
/// `Obstacles::bare_over`: a crag, a roof or a tor's tier may be one no foot
/// reaches, and the proof that nobody climbs out of the zone covers only
/// tops reached from the ground; and under a roof is the inside of a house,
/// which a crack of sky between the roof's halves is no way into), room for
/// a body, and in no
/// doorway, whether its door stands open or shut (`Obstacles::in_doorway`: a
/// vehicle remembers the last spot that answered, `Vehicle::set_down`, and a
/// door shut on it since would leave everyone aboard nowhere to be put). The
/// spot is on the ground. Everyone who leaves a vehicle goes to a spot this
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
        .bare_over(P2::new(x, z), ground, BODY_RADIUS);
    (terrain.flight_map().landable(x, z)
        && terrain.water_level(x, z).is_none()
        && bare
        && terrain
            .obstacles()
            .is_free_at(P2::new(x, z), BODY_RADIUS, Span::on_foot(ground))
        && !terrain
            .obstacles()
            .in_doorway(P2::new(x, z), ground, BODY_RADIUS))
    .then_some(Vec3f { x, y: ground, z })
}

/// Where a body leaving a boat over `(x, z)` may be put in the water, when
/// it may: water a swimmer reaches from the town (`FlightMap::landable`),
/// with room for a body where it would float there (its feet `FLOAT_DRAFT`
/// under the surface) or, where the water is waded, stand on the bed. Water
/// is a road: from there the body swims or wades ashore like anyone. Never in
/// a doorway (a water gate), as on the ground (`landing_spot`).
pub fn water_spot(terrain: &Terrain, x: f32, z: f32) -> Option<Vec3f> {
    if !(x.is_finite() && z.is_finite()) {
        return None;
    }
    terrain.water_level(x, z)?;
    let y = terrain
        .float_height(x, z)
        .unwrap_or_else(|| terrain.ground(x, z));
    (terrain.flight_map().landable(x, z)
        && terrain
            .obstacles()
            .is_free_at(P2::new(x, z), BODY_RADIUS, Span::in_air(y))
        && !terrain
            .obstacles()
            .in_doorway(P2::new(x, z), y, BODY_RADIUS))
    .then_some(Vec3f { x, y, z })
}

/// Where a body leaving a vehicle of this medium over `(x, z)` may be set
/// down: an air vehicle's on the ground (`landing_spot`), a boat's in the
/// water (`water_spot`).
pub fn set_down_spot(terrain: &Terrain, medium: Medium, x: f32, z: f32) -> Option<Vec3f> {
    match medium {
        Medium::Air => landing_spot(terrain, x, z),
        Medium::Water => water_spot(terrain, x, z),
    }
}

/// Where a body leaving a vehicle of this kind at `pose` from `from` (a point
/// of its frame: where on the deck it stands, the seat it sits in) is put,
/// when there is anywhere: down the nearest gangway whose foot is a spot of
/// the vehicle's medium (`set_down_spot`) that is no drop (`no_drop`) and
/// from which the vehicle could be boarded (so a gangway leads through no
/// wall and onto no ledge out of reach), else under the vehicle
/// (`under_the_hull`), which is where everyone leaves a vehicle that has no
/// deck.
pub fn way_off(terrain: &Terrain, kind: &VehicleKind, pose: Pose, from: P2) -> Option<Vec3f> {
    let gangways = kind
        .deck
        .as_ref()
        .map(|deck| deck.gangways_by(from, |g| g.deck))
        .unwrap_or_default();
    gangways
        .iter()
        .find_map(|g| {
            let (x, z) = pose.to_world(g.ground.x, g.ground.z);
            set_down_spot(terrain, kind.medium, x, z).filter(|spot| {
                no_drop(kind, pose, *spot) && in_boarding_reach(terrain, kind, pose, *spot)
            })
        })
        .or_else(|| under_the_hull(terrain, kind, pose))
}

/// Whether an air vehicle's hull this far over something is low over it: no
/// further than one lands from (`VEHICLE_LAND_HEIGHT`), and a hair for the
/// rounding. (The one place that says so: with the hair allowed over the spot
/// people step down to and not over the floor she lies above, a ship just at
/// the limit was low by the one and not by the other; the voyage soak,
/// 2026-12-23.) A height that is no number is not low.
pub fn low_enough(height: f32) -> bool {
    height <= VEHICLE_LAND_HEIGHT + 1e-3
}

/// Whether a body leaving a vehicle at `pose` steps down to `spot` and does
/// not drop to it: an air vehicle is low over it (`low_enough`). A boat lies
/// on the water.
fn no_drop(kind: &VehicleKind, pose: Pose, spot: Vec3f) -> bool {
    kind.medium != Medium::Air || low_enough(pose.pos.y - spot.y)
}

/// The spot under a vehicle a body leaving it may be set down on, when there
/// is one: a spot of its medium (`set_down_spot`) under its middle; for an air
/// vehicle one that is no drop (`no_drop`), under its middle or, where that
/// will not do, under the part of its hull nearest the middle where it will.
///
/// How low a vehicle is, is read under the highest ground its hull is over
/// (`hull_floor`), which is what it would come to rest on. A long hull with
/// its bow over a cliff's top is low there, with its middle over the valley:
/// getting off was a body set down on the valley's floor at no cost, a free
/// way down any height, and so was putting the vehicle away with everyone
/// aboard (the review of 2026-12-22). They get off by the bow, onto the top;
/// and so they do from one that rests on a slope with its bow uphill, whose
/// middle is further over the ground than that (and let nobody off it).
pub fn under_the_hull(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> Option<Vec3f> {
    let spot = |x: f32, z: f32| {
        set_down_spot(terrain, kind.medium, x, z).filter(|spot| no_drop(kind, pose, *spot))
    };
    spot(pose.pos.x, pose.pos.z).or_else(|| {
        if kind.medium != Medium::Air {
            return None;
        }
        let from_middle = |c: &HullCircle| c.x * c.x + c.z * c.z;
        let mut parts: Vec<&HullCircle> = kind.hull.iter().collect();
        parts.sort_by(|a, b| from_middle(a).total_cmp(&from_middle(b)));
        parts.iter().find_map(|c| {
            let (x, z) = pose.to_world(c.x, c.z);
            spot(x, z)
        })
    })
}

/// Whether a body at `at` is near enough to a vehicle at `pose` to go aboard
/// it: within the kind's reach of the hull (the nearest point of any hull
/// circle's rim, and the height between them), along a run a body could make
/// to that circle (distance alone would let a hand through a wall), and with
/// no floor or roof between the body's height and the hull's at the point of
/// the hull nearest the body (the run is flat, so a hull straight over or
/// under the body would otherwise be reached through a deck: a gyrocopter
/// over the inn's roof from inside, a boat under a pier from its deck).
pub fn in_boarding_reach(terrain: &Terrain, kind: &VehicleKind, pose: Pose, at: Vec3f) -> bool {
    let obstacles = terrain.obstacles();
    kind.hull.iter().any(|c| {
        let (x, z) = pose.to_world(c.x, c.z);
        let to_body = ((at.x - x).powi(2) + (at.z - z).powi(2)).sqrt();
        let flat = (to_body - c.r).max(0.0);
        let up = at.y - pose.pos.y;
        (flat * flat + up * up).sqrt() <= kind.boarding_reach
            && obstacles.run_clear_at(P2::of(at), P2::new(x, z), BODY_RADIUS, Span::on_foot(at.y))
            && nothing_between(
                obstacles,
                nearest_inside(x, z, c.r, at, to_body),
                at.y,
                pose.pos.y,
            )
    })
}

/// The point of a hull circle at (x, z) of radius `r` nearest a body at
/// `at` (`to_body` from the circle's middle), drawn `BETWEEN_INSET` inside
/// the rim so a solid the rim only touches is not read as over or under it;
/// the body's own place when it is inside the circle.
fn nearest_inside(x: f32, z: f32, r: f32, at: Vec3f, to_body: f32) -> P2 {
    let reach = (r - BETWEEN_INSET).max(0.0);
    if to_body <= reach {
        return P2::of(at);
    }
    let f = reach / to_body;
    P2::new(x + (at.x - x) * f, z + (at.z - z) * f)
}

/// How far inside a hull circle's rim the boarding reach looks for a floor
/// or a roof between body and hull, m.
const BETWEEN_INSET: f32 = 0.05;

/// Whether no floor or roof stands between a body's feet at `feet` and a
/// hull's base at `base` over `p`: with the hull above, no underside of a
/// solid over a body's width about the point below the base (not over the
/// point alone: a crack between the halves of a roof is no way aboard from
/// inside the house); with it below, no top stood on over the point above
/// the base (the top the body stands on, when there is one).
fn nothing_between(obstacles: &super::obstacles::Obstacles, p: P2, feet: f32, base: f32) -> bool {
    if base > feet {
        obstacles
            .ceiling(p, BODY_RADIUS, feet)
            .is_none_or(|under| under >= base)
    } else {
        obstacles.stand_top(p, feet).is_none_or(|top| top <= base)
    }
}

/// How far out from its owner a boat's berth is looked for, m, and round how
/// many headings from the way the owner faces.
const BERTH_DISTANCES: [f32; 5] = [0.0, 1.5, 3.0, 4.5, 6.0];
const BERTH_BEARINGS: usize = 8;

/// Where a boat summoned by a body at `at` facing `yaw` is put: the nearest
/// place round the body, looked for ahead of it first, where the whole hull
/// floats clear (`afloat_at`), a body could be put in the water under its
/// middle (`water_spot`, where everyone aboard goes if it ends before it has
/// gone anywhere), and the body is in reach of it (`in_boarding_reach`: the
/// owner is seated at its helm at once, so the boat is no way through a
/// wall). Lying the way its owner faces, or across that when it does not
/// fit so (along a bank). `None` where there is no such place: the owner is
/// not in the water or beside it.
pub fn boat_berth(
    terrain: &Terrain,
    kind: &VehicleKind,
    at: Vec3f,
    yaw: f32,
) -> Option<(Pose, Vec3f)> {
    if !(at.x.is_finite() && at.y.is_finite() && at.z.is_finite() && yaw.is_finite()) {
        return None;
    }
    for distance in BERTH_DISTANCES {
        for bearing in 0..BERTH_BEARINGS {
            // Ahead first, then round: a body faces -z turned by its yaw.
            let around = yaw + bearing as f32 * std::f32::consts::TAU / BERTH_BEARINGS as f32;
            let (x, z) = (
                at.x - around.sin() * distance,
                at.z - around.cos() * distance,
            );
            let Some(spot) = water_spot(terrain, x, z) else {
                continue;
            };
            for heading in [yaw, yaw + std::f32::consts::FRAC_PI_2] {
                let lying = Pose {
                    pos: Vec3f { x, y: at.y, z },
                    yaw: wrap_angle(heading),
                };
                if let Some(pose) = afloat_at(terrain, kind, lying)
                    .filter(|pose| in_boarding_reach(terrain, kind, *pose, at))
                {
                    return Some((pose, spot));
                }
            }
            if distance == 0.0 {
                break;
            }
        }
    }
    None
}

/// A vehicle in the world.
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
    /// Who is on its deck, in no seat (nobody ever is on a vehicle without
    /// one). Where on the deck is the body's own (`connection::Place::Deck`).
    pub walkers: Vec<ClientId>,
    /// The last spot under the hull's middle a body could be set down on
    /// (`set_down_spot`): where everyone aboard goes when the vehicle ends,
    /// and where anyone aboard is saved, unless it has landed
    /// (`tick/vehicles.rs`, `landed_on`).
    pub set_down: Vec3f,
    /// Rises with every step taken: the watchers' interpolation.
    pub sequence: u32,
    /// The sequence of the driver's last Move taken into `pose`.
    pub driver_ack: u32,
    /// How fast it moved over the last tick, m/s.
    pub speed_now: f32,
    /// Whether someone has been at the helm since the vehicle was last looked
    /// at for coming to rest (`rest_pose`). The look is taken once, when the
    /// helm empties: nothing but a driver moves a vehicle.
    pub flown: bool,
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

    /// Everyone aboard: in a seat, then on the deck.
    pub fn occupants(&self) -> impl Iterator<Item = ClientId> + '_ {
        self.seats
            .iter()
            .filter_map(|s| *s)
            .chain(self.walkers.iter().copied())
    }

    pub fn is_empty(&self) -> bool {
        self.occupants().next().is_none()
    }

    /// Whether it carries as many as its kind may.
    pub fn is_full(&self) -> bool {
        self.occupants().count() >= self.kind.capacity()
    }

    /// Take a body out of whatever place it has aboard.
    pub fn leave(&mut self, cid: ClientId) {
        for seat in &mut self.seats {
            if *seat == Some(cid) {
                *seat = None;
            }
        }
        self.walkers.retain(|w| *w != cid);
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

    pub(crate) fn rowboat() -> &'static VehicleKind {
        kind("rowboat").expect("the rowboat is in the table")
    }

    /// An air vehicle nobody flies comes to rest on the floor under its hull
    /// from as high as a vehicle lands from, straight down, and from no
    /// higher: over that it hangs where it was left, and so it does over a
    /// thing its hull cannot come down onto. A boat lies where it is.
    #[test]
    fn an_air_vehicle_nobody_flies_comes_to_rest_from_low_and_no_higher() {
        let open = Terrain::flat(40, 10.0, 0.0);
        let ship = kind("airship").expect("the airship ships");
        for kind in [griffon(), gyrocopter(), ship] {
            for up in [0.4, 1.5, VEHICLE_LAND_HEIGHT] {
                let rest = rest_pose(&open, kind, at(3.0, up, -4.0, 0.7))
                    .unwrap_or_else(|| panic!("the {} hangs {up} m up", kind.id));
                assert!(
                    rest.pos.y.abs() < 1e-3
                        && rest.pos.x == 3.0
                        && rest.pos.z == -4.0
                        && rest.yaw == 0.7,
                    "the {} came to rest at {rest:?}",
                    kind.id
                );
                assert!(
                    rest_pose(&open, kind, rest).is_none(),
                    "at rest, the {} stays",
                    kind.id
                );
            }
            for up in [VEHICLE_LAND_HEIGHT + 0.01, 10.0, 80.0, f32::NAN] {
                assert!(
                    rest_pose(&open, kind, at(3.0, up, -4.0, 0.7)).is_none(),
                    "the {} dropped out of the sky from {up} m",
                    kind.id
                );
            }
        }
        // A crate under the gyrocopter's hull, between the points its floor
        // is read at: the ground is her floor, and she may not be on it.
        let yard = flat_with(&[floor_prism(0.25, 0.25, 0.55, 0.55, 0.0, 1.0)]);
        let over = at(0.0, 2.0, 0.0, 0.0);
        assert!(
            hull_floor(&yard, gyrocopter(), over).abs() < 1e-3
                && air_pose_ok(&yard, gyrocopter(), over),
            "she hangs over the yard, the ground her floor"
        );
        assert!(
            rest_pose(&yard, gyrocopter(), over).is_none(),
            "she came down onto a crate"
        );
        // A boat is on its water.
        assert!(rest_pose(&open, rowboat(), at(3.0, 1.0, -4.0, 0.0)).is_none());
    }

    /// A valley with a cliff 40 m high along its north side (ground 2 m
    /// cells, the top north of z = -10, the foot at z = -8).
    pub(crate) fn cliff() -> Terrain {
        let (n, cell) = (40usize, 2.0f32);
        let mut heights = Vec::with_capacity((n + 1) * (n + 1));
        for iz in 0..=n {
            for _ix in 0..=n {
                let z = -40.0 + iz as f32 * cell;
                heights.push(if z <= -10.0 { 40.0 } else { 0.0 });
            }
        }
        // (A terrain's origin is the middle of its grid.)
        Terrain::from_heights(n, cell, [0.0; 3], 0.0, heights).expect("a cliff")
    }

    /// The same edge, 20 m high, with a bank at one side that is walked up.
    pub(crate) fn cliff_with_a_way_up() -> Terrain {
        let (n, cell) = (40usize, 2.0f32);
        let heights = (0..=n)
            .flat_map(|iz| (0..=n).map(move |ix| (ix, iz)))
            .map(|(ix, iz)| {
                let (x, z) = (-40.0 + ix as f32 * cell, -40.0 + iz as f32 * cell);
                match x {
                    _ if z <= -10.0 => 20.0,
                    x if x >= 24.0 => (20.0 - (z + 10.0) * 0.6).max(0.0),
                    _ => 0.0,
                }
            })
            .collect();
        Terrain::from_heights(n, cell, [0.0; 3], 0.0, heights).expect("a cliff")
    }

    /// Getting off an air vehicle is getting off near the ground. The spot
    /// under its middle is no way off when it is further under the hull than a
    /// vehicle lands from, however low the hull is over what its bow is over:
    /// they get off by the bow, when that is ground a foot could have brought
    /// them to.
    #[test]
    fn nobody_steps_off_a_hull_onto_ground_far_below_it() {
        let terrain = cliff();
        let ship = kind("airship").expect("the airship ships");
        // Her bow over the cliff's top, her middle over the valley.
        let over_the_edge = Pose {
            pos: V(0.0, 40.0, -3.0),
            yaw: 0.0,
        };
        assert!(
            (hull_floor(&terrain, ship, over_the_edge) - 40.0).abs() < 1e-3,
            "she is low over the cliff's top"
        );
        assert!(
            landing_spot(&terrain, 0.0, -3.0).is_some_and(|s| s.y.abs() < 1e-3),
            "and the valley's floor is under her middle"
        );
        let deck = P2::new(0.0, 0.0);
        assert!(
            way_off(&terrain, ship, over_the_edge, deck).is_none(),
            "a way off, 40 m down or onto a top nobody walks up to"
        );
        assert!(under_the_hull(&terrain, ship, over_the_edge).is_none());
        // Over a top there is a way up to, the way off is by her bow.
        let walked_up = cliff_with_a_way_up();
        let there = Pose {
            pos: V(0.0, 20.0, -3.0),
            yaw: 0.0,
        };
        for off in [
            way_off(&walked_up, ship, there, deck),
            under_the_hull(&walked_up, ship, there),
        ] {
            let off = off.expect("a way off by her bow");
            assert!((off.y - 20.0).abs() < 1e-3, "put down at {off:?}");
        }
        // Come down into the valley, the same spot is the way off, from on
        // the ground and from as high as a vehicle lands from.
        for up in [0.0, VEHICLE_LAND_HEIGHT] {
            let landed = Pose {
                pos: V(0.0, up, 20.0),
                yaw: 0.0,
            };
            assert!(
                way_off(&terrain, ship, landed, deck).is_some_and(|s| s.y.abs() < 1e-3),
                "no way off {up} m over the valley's floor"
            );
        }
        // A boat is on the water it floats on: nothing to hold it to.
        let afloat = Pose {
            pos: V(0.0, 5.0, 20.0),
            yaw: 0.0,
        };
        assert_eq!(
            under_the_hull(&terrain, rowboat(), afloat).is_some(),
            set_down_spot(&terrain, Medium::Water, 0.0, 20.0).is_some()
        );
    }

    /// A ship that rests on a slope lets everyone off, whichever way she lies
    /// on it. (She rests on the highest ground under her: with her bow uphill
    /// on more than a gentle slope her middle and both gangways are further
    /// over the ground than she may be got off from, and there was no way off
    /// her at all, nor could she be put away. The review of 2026-12-23.)
    #[test]
    fn a_ship_at_rest_on_a_slope_lets_everyone_off() {
        let ship = kind("airship").expect("the airship ships");
        let (n, cell) = (40usize, 2.0f32);
        for grade in [0.1f32, 0.36, 0.5, 0.7, 0.85] {
            let heights = (0..=n)
                .flat_map(|iz| (0..=n).map(move |_| 60.0 - grade * iz as f32 * cell))
                .collect();
            let terrain =
                Terrain::from_heights(n, cell, [0.0; 3], -30.0, heights).expect("a slope");
            for k in 0..8 {
                let mut pose = Pose {
                    pos: V(0.0, 80.0, 0.0),
                    yaw: k as f32 * std::f32::consts::FRAC_PI_4,
                };
                pose.pos.y = hull_floor(&terrain, ship, pose);
                let off = way_off(&terrain, ship, pose, P2::new(0.0, 0.0));
                // (By a gangway too: hers was a step of nearly five metres
                // down, as far as she can be boarded from.)
                let far = VEHICLE_LAND_HEIGHT + 1e-3;
                assert!(
                    off.is_some_and(|s| pose.pos.y - s.y <= far
                        && (s.y - terrain.ground(s.x, s.z)).abs() < 1e-3),
                    "grade {grade}, yaw {:.2}: {off:?} from {pose:?}",
                    pose.yaw
                );
                assert!(
                    under_the_hull(&terrain, ship, pose).is_some(),
                    "grade {grade}, yaw {:.2}: not to be put away",
                    pose.yaw
                );
            }
        }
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
            draft: 0.0,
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
            deck: None,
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

    /// The shipped table loads, and holds the three air kinds of slice 1a
    /// (two single seats and one that carries a passenger) and slice 1b's
    /// boat for six.
    #[test]
    fn the_shipped_table_loads() {
        assert_eq!(griffon().seats.len(), 1);
        assert_eq!(kind("ornithopter").map(|k| k.seats.len()), Some(1));
        assert_eq!(gyrocopter().seats.len(), 2);
        assert!(kind("zeppelin").is_none());
        let boat = rowboat();
        assert_eq!((boat.medium, boat.seats.len()), (Medium::Water, 6));
        assert!(boat.draft > 0.0);
        for k in kinds().iter().filter(|k| k.id != "rowboat") {
            assert_eq!((k.medium, k.draft), (Medium::Air, 0.0), "{}", k.id);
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
        // Only a boat has a draft, and a boat has one.
        bad("top = 2.0", "top = 2.0\ndraft = 0.3", "a draft in the air");
        bad(
            "medium = \"air\"",
            "medium = \"water\"",
            "a boat with no draft",
        );
        let boat = GOOD
            .replace("medium = \"air\"", "medium = \"water\"")
            .replace("top = 2.0", "top = 2.5\ndraft = 0.3")
            .replace("seats = [[0.0, 0.0, 0.0]]", "seats = [[0.0, 0.4, 0.0]]");
        assert!(parse(&boat).is_ok(), "{:?}", parse(&boat));
        assert!(
            parse(&boat.replace("draft = 0.3", "draft = 30.0")).is_err(),
            "a keel 30 m deep loaded"
        );
        assert!(
            parse(&boat.replace("seats = [[0.0, 0.4, 0.0]]", "seats = [[0.0, 0.1, 0.0]]")).is_err(),
            "a seat under the waterline loaded"
        );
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

    /// Under a roof is the inside of a house, and a crack of sky between the
    /// two halves of the roof is no way in or out: nobody is set down
    /// through it, and nobody under it goes aboard a hull that rests on the
    /// roof. A point fits through such a crack; a body does not, and both
    /// rules ask of a body's whole width. Nor is a body set down under a
    /// roof's edge, with its middle under the sky and its side under the
    /// eaves. (Coldrun's roofs have such cracks: with the rule asked of the
    /// point under a body's middle, fourteen spots along one waterfront house
    /// were ground no foot comes to with the doors shut.)
    #[test]
    fn a_crack_between_two_roofs_is_no_way_down_and_no_way_aboard() {
        // Two halves of a roof 3 m up, a hand's breadth of sky between them
        // along x = 0.
        let t = flat_with(&[
            floor_prism(-6.0, -6.0, -0.1, 6.0, 3.0, 3.3),
            floor_prism(0.1, -6.0, 6.0, 6.0, 3.0, 3.3),
        ]);
        assert!(
            t.obstacles()
                .stand_top(P2::new(0.0, 0.0), f32::MAX)
                .is_none(),
            "the crack is open sky over the point"
        );
        assert!(
            landing_spot(&t, 0.0, 0.0).is_none(),
            "set down through a crack in the roof"
        );
        assert!(landing_spot(&t, -3.0, 0.0).is_none(), "under the roof");
        // Outside the eaves: no nearer than a body's width.
        assert!(
            landing_spot(&t, 6.0 + BODY_RADIUS * 0.5, 0.0).is_none(),
            "set down with its side under the eaves"
        );
        assert!(
            landing_spot(&t, 6.0 + BODY_RADIUS + 0.05, 0.0).is_some(),
            "clear of the eaves is bare ground"
        );
        // A gyrocopter at rest on the roof, over the crack; a body in the
        // house, under the crack.
        let gyro = gyrocopter();
        let on_the_roof = at(0.0, 3.3, 0.0, 0.0);
        assert!(air_pose_ok(&t, gyro, on_the_roof));
        let in_the_house = V(0.0, 0.0, 0.0);
        assert!(
            in_boarding_reach(&flat_with(&[]), gyro, on_the_roof, in_the_house),
            "in reach with no roof between"
        );
        assert!(
            !in_boarding_reach(&t, gyro, on_the_roof, in_the_house),
            "boarded through a crack in the roof"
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

    // ── The step: a boat ─────────────────────────────────────────────────

    const WATER_LEVEL: f32 = 9.0;

    /// A plate of 40 cells of 2 m (x and z from -40 to 40) whose height
    /// depends on x alone: dry banks at 10 m, then on each side a shelf a
    /// hand deep, a bed that falls to 4 m and a broad deep middle.
    #[rustfmt::skip]
    const CHANNEL: [f32; 41] = [
        10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0,
        // x = -16: the bank; -14: a hand of water; -12: half a metre
        9.6, 8.9, 8.5, 7.0, 5.0,
        // x = -6 to 6
        4.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0,
        5.0, 7.0, 8.5, 8.9, 9.6,
        10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0,
    ];

    fn channel_ground() -> Terrain {
        let mut heights = Vec::with_capacity(41 * 41);
        for _ in 0..41 {
            heights.extend_from_slice(&CHANNEL);
        }
        Terrain::from_heights(40, 2.0, [0.0; 3], 0.0, heights).expect("a valid ground")
    }

    fn still(level: f32) -> crate::world::water::Water {
        crate::world::water::Water {
            name: "the test water".into(),
            center: [0.0, 0.0],
            level,
            radius: 30.0,
        }
    }

    /// The channel under still water at `WATER_LEVEL`, with `prisms` on it.
    fn lake_with(prisms: &[Prism]) -> Terrain {
        let waters = crate::world::water::Waters::new(vec![still(WATER_LEVEL)]).expect("water");
        channel_ground()
            .with_waters(std::sync::Arc::new(waters))
            .with_obstacles(std::sync::Arc::new(
                Obstacles::from_prisms(prisms).expect("valid prisms"),
            ))
    }

    /// The channel as a river: from z = 38 down to a pool at z = -30, its
    /// surface at each of `levels` (z, level), running at `speed` mid-stream.
    fn river_with(levels: &[(f32, f32)], speed: f32) -> Terrain {
        let mouth = levels.last().expect("a river has points");
        let pool = crate::world::water::Water {
            name: "the test pool".into(),
            center: [0.0, mouth.0],
            level: mouth.1,
            radius: 6.0,
        };
        let river = crate::world::water::River {
            name: "the test river".into(),
            width: 24.0,
            points: levels
                .iter()
                .map(|&(z, level)| crate::world::water::RiverPoint {
                    at: [0.0, z],
                    level,
                    speed,
                })
                .collect(),
        };
        let waters = crate::world::water::Waters::new(vec![pool])
            .and_then(|w| w.with_rivers(vec![river]))
            .expect("valid waters");
        channel_ground().with_waters(std::sync::Arc::new(waters))
    }

    /// A spot as plain numbers, to compare.
    fn xyz(spot: Option<Vec3f>) -> Option<(f32, f32, f32)> {
        spot.map(|v| (v.x, v.y, v.z))
    }

    /// A boat afloat at (x, z), heading `yaw`.
    fn launched(t: &Terrain, k: &VehicleKind, x: f32, z: f32, yaw: f32) -> Pose {
        afloat_at(t, k, at(x, 0.0, z, yaw)).expect("the boat floats there")
    }

    fn row(t: &Terrain, k: &VehicleKind, p: Pose, dir: Vec3f) -> Pose {
        step_water(t, k, p, dir, p.yaw, DT)
    }

    /// The least water under any point a boat's hull is read at.
    fn least_depth(t: &Terrain, k: &VehicleKind, p: Pose) -> f32 {
        let mut least = f32::INFINITY;
        for c in &k.hull {
            let (x, z) = p.to_world(c.x, c.z);
            for (sx, sz) in samples(x, z, c.r) {
                let depth = t.water_level(sx, sz).map_or(0.0, |l| l - t.ground(sx, sz));
                least = least.min(depth);
            }
        }
        least
    }

    /// A boat rides with its base its draft under the surface, goes where it
    /// is rowed at its kind's speed, and is held where the water under any
    /// part of its hull is shallower than its draft: it never leaves the
    /// water and never grounds. Its driver's climb and dive are not read.
    #[test]
    fn a_boat_rides_at_the_waterline_and_is_held_by_the_shallows() {
        let t = lake_with(&[]);
        let boat = rowboat();
        let mut p = launched(&t, boat, 0.0, 0.0, 0.0);
        assert!((p.pos.y - (WATER_LEVEL - boat.draft)).abs() < 1e-4, "{p:?}");
        assert!(water_pose_ok(&t, boat, p));
        // Rowed west, with the helm held hard up as well: one tick's reach,
        // and no rise.
        let next = row(&t, boat, p, V(-1.0, 1.0, 0.0));
        assert!((next.pos.x + boat.speed * DT).abs() < 1e-4, "{next:?}");
        assert_eq!(next.pos.y, p.pos.y, "a boat neither climbs nor dives");
        // On to the western shallows: held with water under all of it.
        for _ in 0..200 {
            p = row(&t, boat, p, V(-1.0, 0.0, 0.0));
            assert!(water_pose_ok(&t, boat, p), "{p:?}");
            assert!(least_depth(&t, boat, p) >= boat.draft, "{p:?}");
        }
        // The shelf a hand deep is at x = -14 and half a metre at -12: the
        // hull's west rim stopped between them, where the water is its draft.
        let rim = p.pos.x - boat.hull[0].r;
        assert!((-13.5..-12.0).contains(&rim), "held with its rim at {rim}");
        let held = row(&t, boat, p, V(-1.0, 0.0, 0.0));
        assert!(same_pose(held, p), "{held:?} from {p:?}");
        // The shallows hold a boat, they do not catch it: it rows off again.
        let off = row(&t, boat, p, V(1.0, 0.0, 0.0));
        assert!(off.pos.x > p.pos.x + 0.2, "{off:?}");
    }

    /// Rowed at a slant into the shallows, a boat slides along them: the
    /// move along the bank is taken when the move into it is not.
    #[test]
    fn a_boat_slides_along_a_bank() {
        let t = lake_with(&[]);
        let boat = rowboat();
        let mut p = launched(&t, boat, 0.0, 0.0, 0.0);
        for _ in 0..200 {
            p = row(&t, boat, p, V(-1.0, 0.0, 0.0));
        }
        // A slanted pull is a shorter one toward the bank, so it may close a
        // little more of the last step's gap first; then it is all slide.
        for _ in 0..20 {
            p = row(&t, boat, p, V(-0.7, 0.0, -0.7));
            assert!(water_pose_ok(&t, boat, p), "{p:?}");
            assert!(least_depth(&t, boat, p) >= boat.draft, "{p:?}");
        }
        let before = p;
        for _ in 0..20 {
            p = row(&t, boat, p, V(-0.7, 0.0, -0.7));
            assert!(water_pose_ok(&t, boat, p), "{p:?}");
        }
        assert!(
            (p.pos.x - before.pos.x).abs() < 1e-3,
            "it went into the bank: {p:?}"
        );
        assert!(p.pos.z < before.pos.z - 3.0, "it did not slide: {p:?}");
    }

    /// A river's current carries a boat as it carries a swimmer: with the
    /// helm still it drifts down the stream at the current's speed, rowed
    /// with it it goes faster than its kind, and against it slower. Still
    /// water carries nothing.
    #[test]
    fn a_rivers_current_carries_a_boat() {
        let boat = rowboat();
        let t = river_with(&[(38.0, WATER_LEVEL), (-30.0, WATER_LEVEL)], 1.2);
        // Mid-stream the current is the river's speed, down -z.
        let p = launched(&t, boat, 0.0, 10.0, 0.0);
        let drifted = row(&t, boat, p, Vec3f::ZERO);
        assert!(
            (drifted.pos.z - (10.0 - 1.2 * DT)).abs() < 1e-4,
            "{drifted:?}"
        );
        assert_eq!(drifted.pos.x, 0.0);
        let with = row(&t, boat, p, V(0.0, 0.0, -1.0));
        assert!(
            (p.pos.z - with.pos.z - (boat.speed + 1.2) * DT).abs() < 1e-4,
            "{with:?}"
        );
        let against = row(&t, boat, p, V(0.0, 0.0, 1.0));
        assert!(
            (against.pos.z - p.pos.z - (boat.speed - 1.2) * DT).abs() < 1e-4,
            "{against:?}"
        );
        // On a lake nothing drifts.
        let lake = lake_with(&[]);
        let q = launched(&lake, boat, 0.0, 10.0, 0.0);
        assert!(same_pose(row(&lake, boat, q, Vec3f::ZERO), q));
    }

    /// A boat lies on gentle water. Where a river's surface falls more
    /// steeply than `BOAT_MAX_GRADE` (a rapid, a chute, the lip of a fall)
    /// no part of the hull goes: the boat is held at the rapid's head with
    /// the current pressing on it, and held at its foot from below. It is
    /// the steepness that holds it, not the drop under the hull: a boat
    /// turned across the stream (a 2 m beam, a hand of fall) is held the
    /// same.
    #[test]
    fn a_boat_is_held_at_the_head_of_a_rapid() {
        let boat = rowboat();
        let low = WATER_LEVEL - 0.8;
        // Level water from z = 38 to 10, a rapid of 8 in 100 down to z = 0,
        // then level to a pool.
        let t = river_with(
            &[
                (38.0, WATER_LEVEL),
                (10.0, WATER_LEVEL),
                (0.0, low),
                (-30.0, low),
            ],
            1.2,
        );
        // Lying along the stream its bow is 2.8 m ahead of its middle; lying
        // across it, its side is 1 m ahead.
        for (yaw, ahead) in [(0.0, 2.8), (std::f32::consts::FRAC_PI_2, 1.0)] {
            let mut p = launched(&t, boat, 0.0, 25.0, yaw);
            for _ in 0..400 {
                p = row(&t, boat, p, V(0.0, 0.0, -1.0));
                assert!(water_pose_ok(&t, boat, p), "{p:?}");
            }
            // Then the current alone, which closes what the last stroke left.
            for _ in 0..100 {
                p = row(&t, boat, p, Vec3f::ZERO);
                assert!(water_pose_ok(&t, boat, p), "{p:?}");
            }
            let lead = p.pos.z - ahead;
            assert!(
                (10.0..10.07).contains(&lead),
                "yaw {yaw}: held with its lead at z = {lead}"
            );
            assert!((p.pos.y - (WATER_LEVEL - boat.draft)).abs() < 1e-3, "{p:?}");
            let held = row(&t, boat, p, Vec3f::ZERO);
            assert!(same_pose(held, p), "{held:?} from {p:?}");
            // From the pool below it is held at the rapid's foot.
            let mut q = launched(&t, boat, 0.0, -15.0, yaw);
            assert!((q.pos.y - (low - boat.draft)).abs() < 1e-3, "{q:?}");
            for _ in 0..400 {
                q = row(&t, boat, q, V(0.0, 0.0, 1.0));
                assert!(water_pose_ok(&t, boat, q), "{q:?}");
            }
            let lead = q.pos.z + ahead;
            assert!(
                (-0.3..0.001).contains(&lead),
                "yaw {yaw}: held with its lead at z = {lead}"
            );
        }
        // A gentle reach (3 in 100) is rowed down, the boat riding down with
        // the water, and up again against the current.
        let gentle = river_with(&[(38.0, WATER_LEVEL), (-30.0, 7.0)], 0.5);
        let mut r = launched(&gentle, boat, 0.0, 30.0, 0.0);
        for _ in 0..200 {
            r = row(&gentle, boat, r, V(0.0, 0.0, -1.0));
            assert!(water_pose_ok(&gentle, boat, r), "{r:?}");
        }
        assert!(
            r.pos.z < -20.0,
            "it did not come down the gentle reach: {r:?}"
        );
        assert!(
            r.pos.y < WATER_LEVEL - 1.2,
            "nor ride down with the water: {r:?}"
        );
        for _ in 0..300 {
            r = row(&gentle, boat, r, V(0.0, 0.0, 1.0));
            assert!(water_pose_ok(&gentle, boat, r), "{r:?}");
        }
        assert!(r.pos.z > 25.0, "it did not come back up: {r:?}");
    }

    /// Where two waters of different levels meet, the surface steps. A hull
    /// rides over a small step and never lies across a large one: a boat is
    /// no way up or down a wall of water.
    #[test]
    fn a_hull_never_lies_across_a_step_in_the_water() {
        let boat = rowboat();
        let two_lakes = |lower: f32| {
            let lake = |z: f32, level: f32| crate::world::water::Water {
                name: "a test lake".into(),
                center: [0.0, z],
                level,
                radius: 8.0,
            };
            // The first claims the ground both reach: the surface steps down
            // at z = -0.2, where the upper lake's reach ends.
            let waters =
                crate::world::water::Waters::new(vec![lake(15.0, WATER_LEVEL), lake(-15.0, lower)])
                    .expect("water");
            channel_ground().with_waters(std::sync::Arc::new(waters))
        };
        // A step of 0.6 m: held with its bow at it.
        let t = two_lakes(WATER_LEVEL - 0.6);
        let mut p = launched(&t, boat, 0.0, 15.0, 0.0);
        for _ in 0..200 {
            p = row(&t, boat, p, V(0.0, 0.0, -1.0));
            assert!(water_pose_ok(&t, boat, p), "{p:?}");
        }
        let bow = p.pos.z - 2.8;
        assert!(
            (-0.2..0.11).contains(&bow),
            "held with its bow at z = {bow}"
        );
        assert!((p.pos.y - (WATER_LEVEL - boat.draft)).abs() < 1e-3, "{p:?}");
        // And from below.
        let mut q = launched(&t, boat, 0.0, -15.0, 0.0);
        for _ in 0..200 {
            q = row(&t, boat, q, V(0.0, 0.0, 1.0));
            assert!(water_pose_ok(&t, boat, q), "{q:?}");
        }
        assert!(q.pos.z + 2.8 < -0.19, "it climbed the step: {q:?}");
        // A step of a hand is ridden over, the boat on the water its middle
        // is over.
        let t = two_lakes(WATER_LEVEL - 0.2);
        let mut p = launched(&t, boat, 0.0, 15.0, 0.0);
        for _ in 0..200 {
            p = row(&t, boat, p, V(0.0, 0.0, -1.0));
            assert!(water_pose_ok(&t, boat, p), "{p:?}");
        }
        assert!(p.pos.z < -15.0, "it was held at a step of a hand: {p:?}");
        assert!(
            (p.pos.y - (WATER_LEVEL - 0.2 - boat.draft)).abs() < 1e-3,
            "{p:?}"
        );
    }

    /// A small hull rowed slantwise at a wall of water never comes out on
    /// the other side of it. The points a hull is read at are a cross along
    /// the world's axes, so on the slant a step as long as one piece of the
    /// way has room for the wall between where the cross was and where it
    /// is next; each piece must also ride within a hand of the piece before
    /// it. Held from above and from below, on all four slants.
    #[test]
    fn a_small_hull_rowed_slantwise_never_hops_a_step_in_the_water() {
        use std::f32::consts::PI;
        let boat = skiff();
        let r = boat.hull[0].r;
        // A round water 4 m in reach in the deep middle of the channel, 0.6 m
        // under the lake round it; written first, it decides the water where
        // both reach.
        let (cx, cz, reach) = (0.0f32, 4.0f32, 4.0f32);
        let low = WATER_LEVEL - 0.6;
        let pot = crate::world::water::Water {
            name: "the test pot".into(),
            center: [cx, cz],
            level: low,
            radius: reach / crate::world::water::WATER_REACH,
        };
        let waters =
            crate::world::water::Waters::new(vec![pot, still(WATER_LEVEL)]).expect("water");
        let t = channel_ground().with_waters(std::sync::Arc::new(waters));
        let (mut rowed, mut room) = (0, 0);
        for quarter in 0..4 {
            let bearing = PI / 4.0 + quarter as f32 * PI / 2.0;
            let (nx, nz) = (bearing.cos(), bearing.sin());
            for outward in [true, false] {
                let way: f32 = if outward { 1.0 } else { -1.0 };
                for a in 0..=60 {
                    // The hull's middle from 0.20 to 0.50 m short of the wall.
                    let short = 0.20 + a as f32 * 0.005;
                    let d = reach - way * short;
                    let Some(from) = afloat_at(&t, &boat, at(cx + nx * d, 0.0, cz + nz * d, 0.0))
                    else {
                        continue;
                    };
                    for s in 0..=8 {
                        // A step of 0.56 to 0.60 m: one piece of the way
                        // (1.5 radii), and more than the cross is wide on
                        // the slant (1.41 radii).
                        let step = 0.56 + s as f32 * 0.005;
                        let pace = step / (boat.speed * DT);
                        let dir = V(nx * way * pace, 0.0, nz * way * pace);
                        let got = step_water(&t, &boat, from, dir, from.yaw, DT);
                        rowed += 1;
                        assert!(water_pose_ok(&t, &boat, got), "{got:?} from {from:?}");
                        assert!(
                            (got.pos.y - from.pos.y).abs() < 1e-3,
                            "it hopped the step: {got:?} from {from:?} by {step} m"
                        );
                        // What the hull's own reading has room for: the end
                        // of the step afloat on the other water.
                        let end = at(
                            from.pos.x + nx * way * step,
                            0.0,
                            from.pos.z + nz * way * step,
                            0.0,
                        );
                        if afloat_at(&t, &boat, end)
                            .is_some_and(|e| (e.pos.y - from.pos.y).abs() > 0.5)
                        {
                            room += 1;
                        }
                    }
                }
            }
        }
        assert!(rowed > 1_000, "too few of the steps began afloat ({rowed})");
        assert!(
            room >= 8,
            "the test holds nothing: no step's end lay afloat past the wall ({room}, r = {r})"
        );
        // Straight at it along an axis it is held too, with its rim at the
        // wall (the reading alone sees that one).
        let mut p = launched(&t, &boat, cx, cz, 0.0);
        for _ in 0..40 {
            p = row(&t, &boat, p, V(0.0, 0.0, -0.3));
            assert!(water_pose_ok(&t, &boat, p), "{p:?}");
        }
        assert!((p.pos.y - (low - boat.draft)).abs() < 1e-3, "{p:?}");
        assert!(p.pos.z - r > cz - reach - 1e-3, "{p:?}");
    }

    /// A boat fast enough for its tick to be tested in pieces is held by a
    /// thin wall standing in the water wherever it starts from: never on the
    /// far side of it, though the end of its step alone would be clear.
    #[test]
    fn a_fast_boat_is_tested_all_the_way() {
        let boat = skiff();
        let r = boat.hull[0].r;
        // A wall a tenth of a metre through across the channel at z = 0.
        let wall = Prism::rect(-20.0, 0.0, 20.0, 0.1, 0.0, 20.0);
        let t = lake_with(&[wall]);
        let reach = boat.speed * DT;
        let mut cleared = 0;
        for k in 0..=110 {
            let z = 0.1 + r + 0.005 + k as f32 * 0.01;
            let from = launched(&t, &boat, 0.0, z, 0.0);
            let got = row(&t, &boat, from, V(0.0, 0.0, -1.0));
            assert!(water_pose_ok(&t, &boat, got), "{got:?}");
            assert!(
                got.pos.z - r >= 0.1 - 1e-3,
                "it went through the wall: {got:?} from {from:?}"
            );
            // Its step's end alone is clear of the wall on the far side.
            if z - reach + r < 0.0 {
                cleared += 1;
            }
        }
        assert!(cleared >= 40, "the test holds nothing ({cleared})");
        // Off the wall it goes its whole reach.
        let from = launched(&t, &boat, 0.0, 10.0, 0.0);
        let got = row(&t, &boat, from, V(0.0, 0.0, 1.0));
        assert!((got.pos.z - (10.0 + reach)).abs() < 1e-3, "{got:?}");
    }

    /// An air vehicle skims a lake at its surface, and where a lower water
    /// meets a higher one the surface between them is a wall. One the hull
    /// can climb in a tick lifts it over; a taller one holds it until its
    /// driver climbs, as a cliff of ground does. (The long soak's find,
    /// 2026-12-15: the step asked the ground and the solids on its way and
    /// never the water, so a hull skimming a tarn was lifted onto the lake
    /// round it in one tick, however high the wall.)
    #[test]
    fn a_wall_of_water_is_climbed_not_flown_into() {
        use std::f32::consts::PI;
        let k = griffon();
        let reach = k.speed * DT;
        let r = k.hull[0].r;
        // A round water 4 m in reach in the deep middle of the channel,
        // `drop` under the lake round it; written first, it decides the
        // water where both reach.
        let (cx, cz, wide) = (0.0f32, 4.0f32, 4.0f32);
        let with_pot = |drop: f32| {
            let pot = crate::world::water::Water {
                name: "the test pot".into(),
                center: [cx, cz],
                level: WATER_LEVEL - drop,
                radius: wide / crate::world::water::WATER_REACH,
            };
            let waters =
                crate::world::water::Waters::new(vec![pot, still(WATER_LEVEL)]).expect("water");
            channel_ground().with_waters(std::sync::Arc::new(waters))
        };
        let out_of = |p: Pose| ((p.pos.x - cx).powi(2) + (p.pos.z - cz).powi(2)).sqrt();

        // A wall taller than a tick's climb. Skimming the pot and flown level
        // and flat out at the lake, the hull is held on the low water with
        // every point it is read at still over the pot, however long it
        // presses and whichever way it came.
        let drop = 1.5;
        assert!(drop > reach + RISE_SLACK, "the wall is taller than a tick");
        let t = with_pot(drop);
        let low = WATER_LEVEL - drop;
        for bearing in [0.0f32, 0.7, PI / 2.0, 2.4, PI, -2.0, -0.9] {
            let (nx, nz) = (bearing.cos(), bearing.sin());
            let mut p = at(cx, low, cz, 0.0);
            assert!(air_pose_ok(&t, k, p), "{p:?}");
            for _ in 0..40 {
                let got = fly(&t, k, p, V(nx, 0.0, nz));
                assert!(air_pose_ok(&t, k, got), "{got:?}");
                assert!(
                    got.pos.y - p.pos.y <= reach + RISE_SLACK + 1e-4,
                    "lifted {} m in a tick: {got:?} from {p:?}",
                    got.pos.y - p.pos.y
                );
                p = got;
            }
            assert!((p.pos.y - low).abs() < 1e-3, "held on the low water: {p:?}");
            assert!(out_of(p) > wide - 2.0 * r - reach, "out at the wall: {p:?}");
            for (sx, sz) in samples(p.pos.x, p.pos.z, r) {
                assert_eq!(t.water_level(sx, sz), Some(low), "{p:?}");
            }
            // Climbed over the wall's top, it flies on across the lake.
            for _ in 0..3 {
                p = fly(&t, k, p, V(0.0, 1.0, 0.0));
            }
            assert!(p.pos.y >= WATER_LEVEL, "{p:?}");
            for _ in 0..10 {
                p = fly(&t, k, p, V(nx, 0.0, nz));
                assert!(air_pose_ok(&t, k, p), "{p:?}");
            }
            assert!(out_of(p) > wide + 2.0, "over the lake: {p:?}");
        }

        // A wall within a tick's climb is ridden up: the hull comes onto the
        // lake at its surface, never lifted further in a tick than it flies.
        let drop = 0.6;
        assert!(drop < reach, "the wall is within a tick");
        let t = with_pot(drop);
        let mut p = at(cx, WATER_LEVEL - drop, cz, 0.0);
        for _ in 0..12 {
            let got = fly(&t, k, p, V(1.0, 0.0, 0.0));
            assert!(air_pose_ok(&t, k, got), "{got:?}");
            assert!(
                got.pos.y - p.pos.y <= reach + RISE_SLACK + 1e-4,
                "{got:?} from {p:?}"
            );
            p = got;
        }
        assert!((p.pos.y - WATER_LEVEL).abs() < 1e-3, "on the lake: {p:?}");
        assert!(out_of(p) > wide + 2.0, "{p:?}");
    }

    /// A boat passes under a bridge its top clears and is stopped by one it
    /// does not fit under; a pier standing in the water stops it whole.
    #[test]
    fn a_boat_fits_under_a_bridge_or_does_not() {
        let boat = rowboat();
        let waterline = WATER_LEVEL - boat.draft;
        // A deck across the channel at z = -10 to -8, a hand over the boat's
        // top; another at z = -22 to -20 a hand under it.
        let high = floor_prism(
            -20.0,
            -10.0,
            20.0,
            -8.0,
            waterline + boat.top + 0.1,
            waterline + boat.top + 0.5,
        );
        let low = floor_prism(
            -20.0,
            -22.0,
            20.0,
            -20.0,
            waterline + boat.top - 0.1,
            waterline + boat.top + 0.5,
        );
        let t = lake_with(&[high, low]);
        let mut p = launched(&t, boat, 0.0, 0.0, 0.0);
        for _ in 0..200 {
            p = row(&t, boat, p, V(0.0, 0.0, -1.0));
            assert!(water_pose_ok(&t, boat, p), "{p:?}");
        }
        // Under the first and up to the second: its bow circle's rim is at
        // the low deck's edge.
        let bow = p.pos.z - 2.8;
        assert!(
            (-20.0..-19.5).contains(&bow),
            "held with its bow at z = {bow}"
        );
        // A pier in mid-channel: the hull stops whole, short of it.
        let pier = Prism::rect(-0.5, -10.0, 0.5, -9.0, 0.0, 20.0);
        let t = lake_with(&[pier]);
        let mut p = launched(&t, boat, 0.0, 0.0, 0.0);
        for _ in 0..200 {
            p = row(&t, boat, p, V(0.0, 0.0, -1.0));
            assert!(water_pose_ok(&t, boat, p), "{p:?}");
        }
        let bow = p.pos.z - 2.8;
        assert!(
            (-9.0..-8.5).contains(&bow),
            "held with its bow at z = {bow}"
        );
        // And it is rowed round the pier: the hull's edge is a metre off its
        // middle, the pier's half a metre.
        let mut p = launched(&t, boat, 3.0, 0.0, 0.0);
        for _ in 0..200 {
            p = row(&t, boat, p, V(0.0, 0.0, -1.0));
        }
        assert!(p.pos.z < -20.0, "it did not pass beside the pier: {p:?}");
    }

    /// A sunken wall whose top lies between a swimmer's feet and a boat's
    /// base stops the boat as it stops the swimmer: a boat goes nowhere a
    /// swimmer could not (rule A14).
    #[test]
    fn a_boat_is_held_by_a_sunken_wall_a_swimmer_cannot_pass() {
        let boat = rowboat();
        let swimmer_feet = WATER_LEVEL - crate::world::water::FLOAT_DRAFT;
        let top = WATER_LEVEL - 0.5;
        // The wall is under the hull's base and over the swimmer's feet,
        // more than a step above them.
        assert!(
            top < WATER_LEVEL - boat.draft && top - swimmer_feet > crate::world::obstacles::STEP_UP
        );
        // A floor (a top stood on), as nearly every solid in the zone is: a
        // column meets any span from the ground up and stops both anyway.
        let wall = floor_prism(-20.0, -10.0, 20.0, -9.0, 0.0, top);
        let t = lake_with(&[wall]);
        // The swimmer at the surface is stopped by it.
        let swum = t.obstacles().resolve_at(
            P2::new(0.0, -8.0),
            P2::new(0.0, -11.0),
            BODY_RADIUS,
            Span::in_air(swimmer_feet),
        );
        assert!(swum.deflected && swum.z > -9.0, "{swum:?}");
        // And so is the boat.
        let mut p = launched(&t, boat, 0.0, 0.0, 0.0);
        for _ in 0..200 {
            p = row(&t, boat, p, V(0.0, 0.0, -1.0));
            assert!(water_pose_ok(&t, boat, p), "{p:?}");
        }
        let bow = p.pos.z - 2.8;
        assert!(bow > -9.0, "rowed over the sunken wall: bow at z = {bow}");
    }

    /// A hull straight over or under a body is not reached through a floor
    /// or a roof between them: a gyrocopter over a
    /// room's roof from inside the room, a boat under a deck from the deck.
    /// With nothing between, the same hull is in reach.
    #[test]
    fn a_hull_is_not_boarded_through_a_floor_or_a_roof() {
        let gyro = gyrocopter();
        let body = V(0.0, 0.0, 0.0);
        let hovering = at(0.0, 3.4, 0.0, 0.0);
        let roof = floor_prism(-5.0, -5.0, 5.0, 5.0, 3.0, 3.3);
        let roofed = flat_with(&[roof]);
        assert!(air_pose_ok(&roofed, gyro, hovering));
        assert!(in_boarding_reach(&flat_with(&[]), gyro, hovering, body));
        assert!(!in_boarding_reach(&roofed, gyro, hovering, body));

        let boat = rowboat();
        let waterline = WATER_LEVEL - boat.draft;
        let (base, top) = (waterline + boat.top + 0.1, waterline + boat.top + 0.4);
        let deck = floor_prism(-6.0, -6.0, 6.0, 6.0, base, top);
        let t = lake_with(&[deck]);
        let under = launched(&t, boat, 0.0, 0.0, 0.0);
        let on_the_deck = V(0.0, top, 0.0);
        assert!(!in_boarding_reach(&t, boat, under, on_the_deck));
        // Beside the deck's edge, over open water, the same boat is reached.
        let beside = launched(&t, boat, 7.6, 0.0, 0.0);
        let at_the_edge = V(5.8, top, 0.0);
        assert!(in_boarding_reach(&t, boat, beside, at_the_edge));
    }

    /// A boat is put on the water its owner is in or beside, in the owner's
    /// reach and never through a wall; with no water near there is no berth.
    #[test]
    fn a_boat_is_berthed_on_the_water_beside_its_owner() {
        let boat = rowboat();
        let t = lake_with(&[]);
        // Standing on the west bank, facing the water (east: a body faces -z
        // turned by its yaw, so -90 degrees).
        let east = -std::f32::consts::FRAC_PI_2;
        let on_the_bank = V(-16.0, t.ground(-16.0, 5.0), 5.0);
        let (pose, spot) = boat_berth(&t, boat, on_the_bank, east).expect("a berth off the bank");
        assert!(water_pose_ok(&t, boat, pose), "{pose:?}");
        assert!(in_boarding_reach(&t, boat, pose, on_the_bank), "{pose:?}");
        assert_eq!(xyz(water_spot(&t, pose.pos.x, pose.pos.z)), xyz(Some(spot)));
        // Facing away from the water it is still found: behind them.
        assert!(boat_berth(&t, boat, on_the_bank, -east).is_some());
        // Swimming in the middle: the boat comes up under them.
        let swimming = V(0.0, WATER_LEVEL - crate::world::water::FLOAT_DRAFT, 3.0);
        let (pose, _) = boat_berth(&t, boat, swimming, 0.0).expect("a berth round a swimmer");
        assert!((pose.pos.x, pose.pos.z) == (0.0, 3.0), "{pose:?}");
        // Far up the bank there is no water in reach.
        let inland = V(-30.0, 10.0, 5.0);
        assert!(boat_berth(&t, boat, inland, east).is_none());
        // A wall along the bank between the owner and the water: no berth,
        // though the water is as near (the owner is seated at once, so the
        // boat would be a way through the wall).
        let wall = Prism::rect(-15.4, -30.0, -15.2, 30.0, 0.0, 30.0);
        let walled = lake_with(&[wall]);
        assert!(boat_berth(&walled, boat, on_the_bank, east).is_none());
        // A position that is no number is no berth.
        assert!(boat_berth(&t, boat, V(f32::NAN, 0.0, 0.0), 0.0).is_none());
    }

    /// The Sundered Bay is open at the plate's edge, and no boat is rowed over
    /// it: from all along the edge, rowed straight at it and at a slant, a boat
    /// stays on water a swimmer reaches with the whole of its hull on the
    /// plate, and gets that far.
    #[test]
    fn no_boat_is_rowed_off_the_sea() {
        let t = crate::world::terrain::compiled()
            .clone()
            .with_obstacles(std::sync::Arc::clone(crate::world::obstacles::compiled()));
        let boat = rowboat();
        let (min_x, min_z) = t.min_corner();
        let half = t.grid_size() as f32 * t.cell_size() * 0.5;
        let (middle_x, middle_z) = (min_x + half, min_z + half);
        let mut launches = 0;
        for (out_x, out_z) in [(-1.0f32, 0.0f32), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
            for along in (-19..=19).map(|i| i as f32 * 100.0) {
                let start = Vec3f {
                    x: middle_x + out_x * (half - 60.0) + out_z * along,
                    y: 0.0,
                    z: middle_z + out_z * (half - 60.0) + out_x * along,
                };
                let Some((launched, _)) = t
                    .float_height(start.x, start.z)
                    .and_then(|y| boat_berth(&t, boat, Vec3f { y, ..start }, 0.0))
                else {
                    continue;
                };
                launches += 1;
                for slant in [-0.7f32, 0.0, 0.7] {
                    let dir = V(out_x + out_z * slant, 0.0, out_z + out_x * slant);
                    let mut p = launched;
                    for _ in 0..300 {
                        p = step(&t, boat, p, dir, (-dir.x).atan2(-dir.z), DT);
                        assert!(water_pose_ok(&t, boat, p), "{p:?}");
                        for c in &boat.hull {
                            let (x, z) = p.to_world(c.x, c.z);
                            let over = (x - middle_x).abs().max((z - middle_z).abs()) + c.r - half;
                            assert!(over <= 0.0, "{over:.2} m over the edge at {p:?}");
                        }
                    }
                    let short = half - (p.pos.x - middle_x).abs().max((p.pos.z - middle_z).abs());
                    assert!(short < 5.0, "held {short:.0} m short of the edge at {p:?}");
                }
            }
        }
        assert!(
            launches >= 10,
            "only {launches} launches along the open sea"
        );
    }

    /// Whoever leaves a boat is put in the water under it: afloat where it is
    /// deep, standing on the bed where it is waded, and never on dry ground,
    /// in a pier, or in water no swimmer reaches.
    #[test]
    fn a_body_leaves_a_boat_into_the_water() {
        let pier = Prism::rect(-0.5, -10.0, 0.5, -9.0, 0.0, 20.0);
        let t = lake_with(&[pier]);
        let float = WATER_LEVEL - crate::world::water::FLOAT_DRAFT;
        assert_eq!(xyz(water_spot(&t, 0.0, 0.0)), Some((0.0, float, 0.0)));
        // Half a metre of water at x = -12: waded.
        assert_eq!(xyz(water_spot(&t, -12.0, 0.0)), Some((-12.0, 8.5, 0.0)));
        assert!(water_spot(&t, -20.0, 0.0).is_none(), "dry ground");
        assert!(water_spot(&t, 0.0, -9.5).is_none(), "inside the pier");
        assert!(water_spot(&t, f32::NAN, 0.0).is_none());
        // Each medium sets down in its own element.
        assert_eq!(
            xyz(set_down_spot(&t, Medium::Water, 0.0, 0.0)),
            xyz(water_spot(&t, 0.0, 0.0))
        );
        assert!(
            set_down_spot(&t, Medium::Air, 0.0, 0.0).is_none(),
            "no landing on a lake"
        );
        assert!(set_down_spot(&t, Medium::Air, -20.0, 0.0).is_some());
        assert!(set_down_spot(&t, Medium::Water, -20.0, 0.0).is_none());
        // A pond the flood from the town never reaches: a hollow walled in by
        // faces. Nothing is put in it and no boat floats on it.
        let n = 21;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 0..n {
                let (dx, dz) = (ix as i64 - 15, iz as i64 - 10);
                // A crater's rim 60 m up round a floor 20 m down.
                if dx.abs() <= 3 && dz.abs() <= 3 {
                    h[iz * n + ix] = if dx.abs() <= 1 && dz.abs() <= 1 {
                        -20.0
                    } else {
                        60.0
                    };
                }
            }
        }
        let crater = crate::world::water::Water {
            name: "the crater".into(),
            center: [50.0, 0.0],
            level: 50.0,
            radius: 12.0,
        };
        let lost = Terrain::from_heights(20, 10.0, [0.0; 3], -30.0, h)
            .expect("a valid ground")
            .with_waters(std::sync::Arc::new(
                crate::world::water::Waters::new(vec![crater]).expect("water"),
            ));
        assert!(
            lost.water_level(50.0, 0.0).is_some(),
            "the crater holds water"
        );
        assert!(water_spot(&lost, 50.0, 0.0).is_none());
        let punt = VehicleKind {
            hull: vec![HullCircle {
                x: 0.0,
                z: 0.0,
                r: 0.5,
            }],
            seats: vec![Seat {
                x: 0.0,
                y: 0.35,
                z: 0.0,
            }],
            ..rowboat().clone()
        };
        punt.check().expect("a valid punt");
        assert!(afloat_at(&lost, &punt, at(50.0, 0.0, 0.0, 0.0)).is_none());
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
    /// The still waters, each one's level, centre and radius. The first
    /// listed claims the ground two reach. First a pot: a small round water
    /// (4.75 m in reach) in the third of the others, 0.6 m under it, so its
    /// wall faces every way and a hull can be rowed at it slantwise. Then
    /// the waters down the trench, north to south, each taking over where
    /// the reach of the one before it ends, a step lower: the mere the river
    /// runs into; 0.15 m down, a step a hull rides over; 0.4 m down, one
    /// only the far end of a long hull may lie across; 0.6 m down, one no
    /// hull lies across. (Down the trench's middle the steps are at
    /// z = -8.5, where the reach of the river's mouth ends, -19.7 and
    /// -31.7.)
    const FIXTURE_WATERS: [(f32, [f32; 2], f32); 5] = [
        (FIXTURE_POT.0, [FIXTURE_POT.1, FIXTURE_POT.2], FIXTURE_POT.3),
        (-1.0, [-40.0, 8.0], 7.0),
        (-1.15, [-40.0, 5.0], 13.0),
        (-1.55, [-40.0, -7.0], 13.0),
        (-2.15, [-40.0, -44.0], 8.0),
    ];
    /// The pot: its level, its centre's x and z, and its radius.
    const FIXTURE_POT: (f32, f32, f32, f32) = (-2.15, -40.0, -25.7, 2.5);
    /// Where the steps in the still water cross the trench's middle, and
    /// how many of the boats' steps must begin within a hull's length of
    /// each for the file to hold the rule about them.
    const FIXTURE_WATER_STEPS: [f32; 3] = [-8.5, -19.7, -31.7];
    const FIXTURE_STEPS_AT_A_STEP: usize = 12;
    /// The thin walls standing in the water (weirs), a tenth of a metre
    /// through, as boxes: least x and z, greatest x and z. Two across the
    /// trench and two along it, on the mere, on the second and the fourth
    /// still water and on the river's lower reach.
    const FIXTURE_WEIRS: [(f32, f32, f32, f32); 4] = [
        (-42.5, 4.0, -38.5, 4.1),
        (-38.0, -16.0, -37.9, -12.0),
        (-42.0, -36.5, -38.0, -36.4),
        (-41.6, 18.0, -41.5, 22.0),
    ];
    /// Shoals: floors under the still water, as boxes (least x and z,
    /// greatest x and z) with their tops, 0.7 m under the surface: over the
    /// feet of a swimmer there (1.3 m under) by more than a step, under the
    /// base of every boat but the scow. One across half the trench in the
    /// second still water, one in the lowest.
    const FIXTURE_SHOALS: [(f32, f32, f32, f32, f32); 2] = [
        (-44.0, -14.5, -38.0, -13.5, -1.85),
        (-42.0, -40.0, -37.0, -39.0, -2.85),
    ];
    /// How many cases of air hulls flown level at the wall of water between
    /// the lowest still water and the one above it (0.6 m) the file holds,
    /// and how many of them the wall must hold (a barge, whose reach in a
    /// tick is under the wall; the other kinds are lifted over it).
    const FIXTURE_WALL_CASES: usize = 60;
    const FIXTURE_WALL_HELD: usize = 6;
    /// How many of the boats' steps must be ones whose end alone would be
    /// afloat while the way to it is not (a weir, a step in the water, a
    /// shoal crossed between two pieces of a fast boat's step), and how many
    /// of those must be the pot's wall taken slantwise: the file holds the
    /// rule that a boat's step is tested all the way only by these.
    const FIXTURE_STEPS_PAST: usize = 24;
    const FIXTURE_STEPS_SLANTED: usize = 6;
    /// How many steps slantwise at the pot's wall the file keeps at most.
    const FIXTURE_SLANT_CASES: usize = 48;
    /// The river that runs down the trench into the lake's north end: its
    /// width, and each point of its line from the source down (x, z, the
    /// level of its surface there, the current mid-stream). A gentle reach, a
    /// rapid no boat lies on, and a gentle reach again to the mouth; the line
    /// wanders, so its bends and the way it runs are part of the answers.
    const FIXTURE_RIVER_WIDTH: f32 = 20.0;
    const FIXTURE_RIVER: [(f32, f32, f32, f32); 4] = [
        (-41.0, 38.0, -0.2, 1.2),
        (-39.0, 30.0, -0.3, 1.0),
        (-40.5, 24.0, -0.9, 1.3),
        (-40.0, 14.0, -1.0, 0.6),
    ];
    /// How many cases of each kind the file holds: steps in the air, steps on
    /// the water, floors under a hull, and where a boat rides or does not.
    const FIXTURE_STEPS: usize = 800;
    const FIXTURE_BOAT_STEPS: usize = 400;
    const FIXTURE_FLOORS: usize = 150;
    const FIXTURE_FLOATS: usize = 120;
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
# What one tick (0.05 s) of a vehicle's step answers over a small scenery, for
# the client's tools/check_vehicle_step.gd to replay through its copy.
# ground cells cell_size floor h0 .. hn  (a plate centred on the origin; the
#   height depends on x alone: a line through these heights, the first at
#   x = -cells * cell_size / 2; never under the floor)
# water level centre_x centre_z radius  (over ground lower than the level,
#   within a still water's reach of the centre: WATER_REACH radii; where two
#   reach, the one written first)
# river width n x z level speed ...  (its line from the source down; within
#   its reach the river decides the water)
# prism flags base top sight_scale n x z ...
# kind id medium speed turn_rate top draft n x z r ...
# step kind x y z yaw dir_x dir_y dir_z want_yaw -> x y z yaw
# floor kind x y z yaw -> the floor under the hull
# afloat kind x z yaw -> the height a boat's base rides at there, or none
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
            draft: 0.0,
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
            deck: None,
        };
        kind.check().expect("the test raft is a valid kind");
        kind
    }

    /// A small test boat: one circle on its middle (a turn sweeps nothing),
    /// quick, a shallow draft.
    fn punt() -> VehicleKind {
        let kind = VehicleKind {
            id: "punt".into(),
            name: "Test Punt".into(),
            medium: Medium::Water,
            speed: 8.0,
            turn_rate: 5.0,
            top: 2.3,
            draft: 0.15,
            boarding_reach: 4.0,
            park_secs: 300,
            hull: vec![HullCircle {
                x: 0.0,
                z: 0.0,
                r: 0.7,
            }],
            seats: vec![Seat {
                x: 0.0,
                y: 0.3,
                z: 0.0,
            }],
            deck: None,
        };
        kind.check().expect("the test punt is a valid kind");
        kind
    }

    /// A test boat as thin and as fast as a kind may be: one circle of
    /// 0.4 m at 40 m/s, so a tick's step is tested in four pieces.
    fn skiff() -> VehicleKind {
        let kind = VehicleKind {
            id: "skiff".into(),
            name: "Test Skiff".into(),
            medium: Medium::Water,
            speed: 40.0,
            turn_rate: 20.0,
            top: 2.3,
            draft: 0.3,
            boarding_reach: 4.0,
            park_secs: 300,
            hull: vec![HullCircle {
                x: 0.0,
                z: 0.0,
                r: 0.4,
            }],
            seats: vec![Seat {
                x: 0.0,
                y: 0.3,
                z: 0.0,
            }],
            deck: None,
        };
        kind.check().expect("the test skiff is a valid kind");
        kind
    }

    /// A wide, deep test boat: two circles abreast and one astern, a keel
    /// that grounds where the others float, tall enough to meet a low deck.
    fn scow() -> VehicleKind {
        let circle = |x: f32, z: f32| HullCircle { x, z, r: 1.2 };
        let seat = |x: f32, z: f32| Seat { x, y: 1.0, z };
        let kind = VehicleKind {
            id: "scow".into(),
            name: "Test Scow".into(),
            medium: Medium::Water,
            speed: 5.0,
            turn_rate: 1.5,
            top: 3.2,
            draft: 0.9,
            boarding_reach: 4.0,
            park_secs: 300,
            hull: vec![circle(-1.1, 0.0), circle(1.1, 0.0), circle(0.0, 1.8)],
            seats: vec![seat(-1.1, 0.0), seat(1.1, 0.0), seat(0.0, 1.8)],
            deck: None,
        };
        kind.check().expect("the test scow is a valid kind");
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
        // Weirs: thin walls standing in the water from under the bed to over
        // any boat's top. What a fast boat's step must not carry it across
        // between two tests.
        for (x0, z0, x1, z1) in FIXTURE_WEIRS {
            prisms.push(Prism::rect(x0, z0, x1, z1, -7.0, 4.0));
        }
        // Shoals: floors under the water whose tops lie between a swimmer's
        // feet and a shallow hull's base, which a boat must not ride over
        // (it goes nowhere a swimmer could not).
        for (x0, z0, x1, z1, top) in FIXTURE_SHOALS {
            let mut shoal = Prism::rect(x0, z0, x1, z1, -7.0, top);
            shoal.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            prisms.push(shoal);
        }
        (prisms, walls)
    }

    /// The scenery the fixtures' answers are made on, and the kinds they are
    /// made for: the shipped ones, and test hulls for what no shipped kind
    /// has (in the air the barge, long and tall, and the raft, wide; on the
    /// water the punt, one small circle, the scow, wide and deep, and the
    /// skiff, thin and fast enough for a tick's step to be tested in
    /// pieces).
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
            let river = crate::world::water::River {
                name: "Fixture Run".into(),
                width: FIXTURE_RIVER_WIDTH,
                points: FIXTURE_RIVER
                    .iter()
                    .map(|&(x, z, level, speed)| crate::world::water::RiverPoint {
                        at: [x, z],
                        level,
                        speed,
                    })
                    .collect(),
            };
            let waters = crate::world::water::Waters::new(
                FIXTURE_WATERS
                    .iter()
                    .enumerate()
                    .map(|(i, &(level, center, radius))| crate::world::water::Water {
                        name: format!("Fixture Water {}", i + 1),
                        center,
                        level,
                        radius,
                    })
                    .collect(),
            )
            .and_then(|w| w.with_rivers(vec![river]))
            .expect("valid waters");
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
            kinds.push(punt());
            kinds.push(scow());
            kinds.push(skiff());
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
            for (level, center, radius) in FIXTURE_WATERS {
                writeln!(
                    out,
                    "water {:?} {:?} {:?} {:?}",
                    level, center[0], center[1], radius
                )
                .unwrap();
            }
            write!(out, "river {FIXTURE_RIVER_WIDTH:?} {}", FIXTURE_RIVER.len()).unwrap();
            for (x, z, level, speed) in FIXTURE_RIVER {
                write!(out, " {x:?} {z:?} {level:?} {speed:?}").unwrap();
            }
            out.push('\n');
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
                    "kind {} {} {:?} {:?} {:?} {:?} {}",
                    k.id,
                    match k.medium {
                        Medium::Air => "air",
                        Medium::Water => "water",
                    },
                    k.speed,
                    k.turn_rate,
                    k.top,
                    k.draft,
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
        // And every stretch of the fixtures' water is water a swimmer
        // reaches, so the flight map never has a say in where a boat lies
        // (the client holds none).
        let mut x = -FIXTURE_HALF_X - 5.7;
        while x <= FIXTURE_HALF_X + 6.0 {
            let mut z = -FIXTURE_HALF_Z - 5.7;
            while z <= FIXTURE_HALF_Z + 6.0 {
                assert!(
                    t.water_level(x, z).is_none() || map.landable(x, z),
                    "the fixtures' water is not reached at {x}, {z}"
                );
                z += 0.7;
            }
            x += 0.7;
        }
        let air: Vec<&VehicleKind> = w.kinds.iter().filter(|k| k.medium == Medium::Air).collect();
        let boats: Vec<&VehicleKind> = w
            .kinds
            .iter()
            .filter(|k| k.medium == Medium::Water)
            .collect();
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
            let k = air[tries % air.len()];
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

        // At the wall of water: air hulls at rest on the lowest still water
        // (the pot, and south of the step at z = -31.7), flown level at the
        // water 0.6 m above it. A hull whose climb in a tick is under the wall is
        // held there; the others are lifted over it. (Its own generator, so
        // the cases above and below are the same as without it.)
        let mut wall_rng = rand::rngs::StdRng::seed_from_u64(0x0A1B_3A11);
        let (low_water, step_z) = (FIXTURE_WATERS[4].0, FIXTURE_WATER_STEPS[2]);
        let (mut wall_kept, mut wall_held, mut wall_tries) = (0usize, 0usize, 0usize);
        while wall_kept < FIXTURE_WALL_CASES {
            wall_tries += 1;
            assert!(
                wall_tries < 200_000,
                "the wall of water's fixtures do not fill ({wall_kept} kept)"
            );
            // Half of them the barge, the one kind the wall holds.
            let k = if wall_tries % 2 == 0 {
                air.iter()
                    .copied()
                    .find(|k| k.id == "barge")
                    .expect("the fixtures fly a barge")
            } else {
                air[(wall_tries / 2) % air.len()]
            };
            // The barge in the pot (its wall faces every way; the barge just
            // fits in it), flown any way level; the others on the lowest
            // water with their front within two metres of its step, flown
            // at the step.
            let (x, z, yaw, toward) = if k.id == "barge" {
                let yaw = wall_rng.gen_range(-PI..PI);
                let bearing = wall_rng.gen_range(-PI..PI);
                (
                    FIXTURE_POT.1 + wall_rng.gen_range(-0.1..0.1f32),
                    FIXTURE_POT.2 + wall_rng.gen_range(-0.1..0.1f32),
                    yaw,
                    (bearing.cos(), bearing.sin()),
                )
            } else {
                let yaw = if wall_rng.gen_bool(0.3) {
                    0.0
                } else {
                    wall_rng.gen_range(-PI..PI)
                };
                let front = k
                    .hull
                    .iter()
                    .map(|c| pose_at(0.0, 0.0, 0.0, yaw).to_world(c.x, c.z).1 + c.r)
                    .fold(0.0, f32::max);
                let x = wall_rng.gen_range(-41.5..-38.5f32);
                let z = step_z - front - wall_rng.gen_range(0.0..2.0f32);
                (x, z, yaw, (wall_rng.gen_range(-0.2..0.2f32), 1.0))
            };
            let y = hull_floor(t, k, pose_at(x, -100.0, z, yaw));
            if (y - low_water).abs() > 1e-3 {
                continue;
            }
            let from = pose_at(x, y, z, yaw);
            if !air_pose_ok(t, k, from) {
                continue;
            }
            let part = if wall_rng.gen_bool(0.3) {
                wall_rng.gen_range(0.3..1.0)
            } else {
                1.0
            };
            let dir = V(toward.0 * part, 0.0, toward.1 * part).clamp_length(1.0);
            let want_yaw = if wall_rng.gen_bool(0.5) {
                yaw
            } else {
                wrap_angle(yaw + wall_rng.gen_range(-1.0..1.0))
            };
            let answer = step_air(t, k, from, dir, want_yaw, DT);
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
                let got = step_air(
                    t,
                    k,
                    pose_at(x + nx, y, z + nz, yaw + nyaw),
                    dir,
                    want_yaw,
                    DT,
                );
                got.pos.distance_to(answer.pos) <= 2.0 * FIXTURE_NEAR
                    && wrap_angle(got.yaw - answer.yaw).abs() <= 2.0 * FIXTURE_NEAR
            });
            if !steady {
                continue;
            }
            // Held: on the low water still, short of half the whole move.
            let whole = k.speed * DT * dir.clamp_length(1.0).length();
            let moved = ((answer.pos.x - x).powi(2) + (answer.pos.z - z).powi(2)).sqrt();
            if (answer.pos.y - low_water).abs() < 1e-3 && moved < 0.5 * whole {
                wall_held += 1;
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
            wall_kept += 1;
        }
        assert!(
            wall_held >= FIXTURE_WALL_HELD,
            "the wall of water held {wall_held} of the {wall_kept} cases at it"
        );

        // On the water: the river down the trench, the mere it runs into and
        // the still waters below it, each a step lower.
        // What stands in the water or over it (a corner of it over the wet).
        let wet: Vec<&Prism> = w
            .prisms
            .iter()
            .filter(|q| q.flags & FLAG_WALK != 0)
            .filter(|q| q.corners.iter().any(|c| t.water_level(c.x, c.z).is_some()))
            .collect();
        assert!(
            wet.len() >= 4,
            "too little stands in the fixtures' water ({} solids)",
            wet.len()
        );
        let nudges = [
            (NUDGE, 0.0, 0.0),
            (-NUDGE, 0.0, 0.0),
            (0.0, NUDGE, 0.0),
            (0.0, -NUDGE, 0.0),
            (0.0, 0.0, TURN_NUDGE),
            (0.0, 0.0, -TURN_NUDGE),
        ];
        let fleetest = (0..boats.len())
            .max_by(|a, b| {
                let pace = |i: &usize| boats[*i].speed / boats[*i].min_radius();
                pace(a).total_cmp(&pace(b))
            })
            .expect("the fixtures have boats");
        assert!(
            boats[fleetest].speed * DT >= SWEEP_PIECE * boats[fleetest].min_radius(),
            "no boat in the fixtures rows a piece of its way in a tick"
        );
        let mut kept_by = vec![0usize; boats.len()];
        let mut slant_kept = 0usize;
        let mut steps = 0;
        let mut tries = 0;
        let mut at_a_step = [0usize; FIXTURE_WATER_STEPS.len()];
        let (mut past, mut slanted) = (0usize, 0usize);
        while steps < FIXTURE_BOAT_STEPS {
            tries += 1;
            assert!(
                tries < 400_000,
                "the boat fixtures do not fill ({steps} kept)"
            );
            // Which case (below). The slant at the pot's wall is rowed by the
            // boat that goes furthest in a tick for its size: only one whose
            // tick is a whole piece of its way has room to hop the wall.
            // Any other is rowed by the boat with the fewest steps kept so far
            // (a thin hull floats nearly anywhere and a long one seldom, so
            // taking turns would leave the file to the thin one).
            let case = match rng.gen_range(0..16) {
                // (Enough of the slant: the rest of the file is the others'.)
                slant if slant >= 14 && slant_kept >= FIXTURE_SLANT_CASES => slant - 14,
                case => case,
            };
            let ki = if case >= 14 {
                fleetest
            } else {
                (0..boats.len())
                    .min_by_key(|i| kept_by[*i])
                    .expect("the fixtures have boats")
            };
            let k = boats[ki];
            let yaw: f32 = if rng.gen_bool(0.15) {
                [0.0, PI / 2.0, -PI / 2.0, -PI][rng.gen_range(0..4)]
            } else {
                rng.gen_range(-PI..PI)
            };
            // One circle of the hull, and where it is from the hull's middle.
            let circle = k.hull[rng.gen_range(0..k.hull.len())];
            let (ox, oz) = {
                let (wx, wz) = pose_at(0.0, 0.0, 0.0, yaw).to_world(circle.x, circle.z);
                (wx, wz)
            };
            // A direction set here is rowed as it is (the cases below).
            let mut rowed: Option<Vec3f> = None;
            let mut on_the_slant = false;
            // Where, and what it is rowed at.
            let (x, z, aim): (f32, f32, Option<(f32, f32)>) = match case {
                // Straight at a weir from short of it, one circle of the
                // hull leading: from a hair off it to as far as a fast boat's
                // step would clear it from.
                12 | 13 => {
                    let (x0, z0, x1, z1) = FIXTURE_WEIRS[rng.gen_range(0..FIXTURE_WEIRS.len())];
                    let gap = circle.r
                        + if rng.gen_bool(0.4) {
                            rng.gen_range(0.005..0.25f32)
                        } else {
                            rng.gen_range(0.25..1.1f32)
                        };
                    let near_side = rng.gen_bool(0.5);
                    let (cx, cz, dir) = if x1 - x0 < 0.2 {
                        let cz = rng.gen_range(z0 + 0.5..z1 - 0.5);
                        if near_side {
                            (x0 - gap, cz, V(1.0, 0.0, 0.0))
                        } else {
                            (x1 + gap, cz, V(-1.0, 0.0, 0.0))
                        }
                    } else {
                        let cx = rng.gen_range(x0 + 0.5..x1 - 0.5);
                        if near_side {
                            (cx, z0 - gap, V(0.0, 0.0, 1.0))
                        } else {
                            (cx, z1 + gap, V(0.0, 0.0, -1.0))
                        }
                    };
                    rowed = Some(dir);
                    (cx - ox, cz - oz, None)
                }
                // Slantwise at the pot's wall, from inside it or from
                // outside, by a step as long as one piece of the hull's way:
                // the hull's cross of points has room for the wall between
                // two pieces.
                14 | 15 => {
                    let (_, px, pz, radius) = FIXTURE_POT;
                    let reach = radius * crate::world::water::WATER_REACH;
                    let bearing = PI / 4.0
                        + rng.gen_range(0..4) as f32 * PI / 2.0
                        + rng.gen_range(-0.02..0.02f32);
                    let (nx, nz) = (bearing.cos(), bearing.sin());
                    let way: f32 = if rng.gen_bool(0.5) { 1.0 } else { -1.0 };
                    let small = k.min_radius();
                    let short = small * rng.gen_range(0.66..0.83f32);
                    let step = small * rng.gen_range(1.43..1.495f32);
                    let pace = (step / (k.speed * DT)).min(1.0);
                    let d = reach - way * short;
                    rowed = Some(V(nx * way * pace, 0.0, nz * way * pace));
                    on_the_slant = true;
                    (px + nx * d - ox, pz + nz * d - oz, None)
                }
                // By a side of the trench, where the water shoals.
                0..=2 => {
                    let side: f32 = if rng.gen_bool(0.5) { -1.0 } else { 1.0 };
                    let x = -40.0 + side * rng.gen_range(3.0..9.5f32);
                    let z = rng.gen_range(-38.0..38.0f32);
                    let at = (x + side * 10.0, z + rng.gen_range(-3.0..3.0f32));
                    (x, z, Some(at))
                }
                // Above the rapid's head or below its foot.
                3 | 4 => {
                    let (edge, toward): (f32, f32) = if rng.gen_bool(0.5) {
                        (30.0, -1.0)
                    } else {
                        (24.0, 1.0)
                    };
                    let x = -40.0 + rng.gen_range(-4.0..4.0f32);
                    let z = edge - toward * rng.gen_range(0.0..5.0f32);
                    let at = (x + rng.gen_range(-2.0..2.0f32), edge + toward * 8.0);
                    (x, z, Some(at))
                }
                // By something standing in the water or over it.
                5..=7 => {
                    let q = wet[rng.gen_range(0..wet.len())];
                    let c = q.corners[rng.gen_range(0..q.corners.len())];
                    (
                        c.x + rng.gen_range(-4.0..4.0f32),
                        c.z + rng.gen_range(-4.0..4.0f32),
                        Some(middle(q)),
                    )
                }
                // By a step in the still water, rowed at it from above or
                // from below.
                8 | 9 => {
                    let edge = FIXTURE_WATER_STEPS[rng.gen_range(0..FIXTURE_WATER_STEPS.len())];
                    let toward: f32 = if rng.gen_bool(0.5) { -1.0 } else { 1.0 };
                    let x = -40.0 + rng.gen_range(-4.0..4.0f32);
                    let z = edge - toward * rng.gen_range(0.5..5.0f32);
                    (
                        x,
                        z,
                        Some((x + rng.gen_range(-1.5..1.5f32), edge + toward * 8.0)),
                    )
                }
                // Anywhere on it.
                _ => (
                    -40.0 + rng.gen_range(-9.0..9.0f32),
                    rng.gen_range(-38.0..38.0f32),
                    None,
                ),
            };
            if !(x.abs() <= FIXTURE_HALF_X && z.abs() <= FIXTURE_HALF_Z) {
                continue;
            }
            let Some(from) = afloat_at(t, k, pose_at(x, 0.0, z, yaw)) else {
                continue;
            };
            // Which way: nowhere (the current alone), along an axis, at what
            // it is by, or any way across the water; now and then with a
            // climb or a dive in it, which a boat does not read, and now and
            // then longer than a direction may be.
            let unit2 = |dx: f32, dz: f32| {
                let len = (dx * dx + dz * dz).sqrt();
                (len > 0.05).then(|| (dx / len, dz / len))
            };
            let any2 = (rng.gen_range(-1.0..1.0f32), rng.gen_range(-1.0..1.0f32));
            let lift: f32 = [0.0, 0.0, 0.0, 0.6, -0.6][rng.gen_range(0..5)];
            let part: f32 = if rng.gen_bool(0.25) {
                rng.gen_range(0.2..1.0)
            } else {
                1.0
            };
            let pick = rng.gen_range(0..20);
            let mut dir = match (rowed, aim) {
                (Some(dir), _) => dir,
                (None, aim) => match aim {
                    Some(at) if pick >= 6 => match unit2(at.0 - x, at.1 - z) {
                        Some((dx, dz)) => V(dx * part, lift, dz * part),
                        None => continue,
                    },
                    _ => match pick % 10 {
                        0 | 1 => V(0.0, lift, 0.0),
                        2 => V(part, 0.0, 0.0),
                        3 => V(-part, 0.0, 0.0),
                        4 => V(0.0, 0.0, part),
                        5 => V(0.0, 0.0, -part),
                        _ => match unit2(any2.0, any2.1) {
                            Some((dx, dz)) => V(dx * part, lift, dz * part),
                            None => continue,
                        },
                    },
                },
            };
            if rowed.is_none() && rng.gen_bool(0.05) {
                dir = V(dir.x * 1.7, dir.y * 1.7, dir.z * 1.7);
            }
            let want_yaw = if rng.gen_bool(0.4) || rowed.is_some() {
                yaw
            } else {
                wrap_angle(yaw + rng.gen_range(-PI..PI))
            };
            let answer = step_water(t, k, from, dir, want_yaw, DT);
            // Steady: the same answer from a start a hair off each way (and
            // a boat does float a hair off each way).
            let steady = nudges.iter().all(|&(nx, nz, nyaw)| {
                afloat_at(t, k, pose_at(x + nx, 0.0, z + nz, yaw + nyaw)).is_some_and(|near| {
                    let got = step_water(t, k, near, dir, want_yaw, DT);
                    got.pos.distance_to(answer.pos) <= 2.0 * FIXTURE_NEAR
                        && wrap_angle(got.yaw - answer.yaw).abs() <= 2.0 * FIXTURE_NEAR
                })
            });
            // Plain: the whole pull, the whole of the current and the whole
            // turn, nothing in the way.
            let reach = k.speed * DT;
            let flat = V(dir.x, 0.0, dir.z).clamp_length(1.0);
            let (cx, cz) = t.current(x, z);
            let turn = wrap_angle(want_yaw - yaw).clamp(-k.turn_rate * DT, k.turn_rate * DT);
            let plain = same_pose(
                answer,
                pose_at(
                    x + flat.x * reach + cx * DT,
                    answer.pos.y,
                    z + flat.z * reach + cz * DT,
                    wrap_angle(yaw + turn),
                ),
            );
            if !steady || (plain && steps % 2 == 0) {
                continue;
            }
            // Past something: the end of the whole pull alone would be
            // afloat, and the boat is not there.
            let end_afloat = afloat_at(
                t,
                k,
                pose_at(
                    x + flat.x * reach + cx * DT,
                    0.0,
                    z + flat.z * reach + cz * DT,
                    wrap_angle(yaw + turn),
                ),
            )
            .is_some();
            if end_afloat && !plain {
                past += 1;
                if on_the_slant {
                    slanted += 1;
                }
            }
            writeln!(
                out,
                "step {} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} -> {:?} {:?} {:?} {:?}",
                k.id,
                x,
                from.pos.y,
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
            for (i, edge) in FIXTURE_WATER_STEPS.iter().enumerate() {
                if (z - edge).abs() <= 6.0 {
                    at_a_step[i] += 1;
                }
            }
            kept_by[ki] += 1;
            if on_the_slant {
                slant_kept += 1;
            }
            steps += 1;
        }
        assert!(
            at_a_step.iter().all(|n| *n >= FIXTURE_STEPS_AT_A_STEP),
            "too few of the boats' steps begin by a step in the still water: {at_a_step:?}"
        );
        assert!(
            past >= FIXTURE_STEPS_PAST && slanted >= FIXTURE_STEPS_SLANTED,
            "too few of the boats' steps are held short of an end that alone would be \
             afloat ({past}, {slanted} of them slantwise at the pot's wall)"
        );

        let mut floors = 0;
        let mut tries = 0;
        while floors < FIXTURE_FLOORS {
            tries += 1;
            assert!(
                tries < 100_000,
                "the floor fixtures do not fill ({floors} kept)"
            );
            let k = air[tries % air.len()];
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

        // Where a boat rides, and where none does (the shoals, the rapid, a
        // solid, past the water's end): turn and turn about.
        let mut floats = 0;
        let mut tries = 0;
        while floats < FIXTURE_FLOATS {
            tries += 1;
            assert!(
                tries < 200_000,
                "the afloat fixtures do not fill ({floats} kept)"
            );
            let k = boats[tries % boats.len()];
            let (x, z): (f32, f32) = match rng.gen_range(0..4) {
                0 => {
                    let q = wet[rng.gen_range(0..wet.len())];
                    let c = q.corners[rng.gen_range(0..q.corners.len())];
                    (
                        c.x + rng.gen_range(-3.0..3.0f32),
                        c.z + rng.gen_range(-3.0..3.0f32),
                    )
                }
                1 => (
                    -40.0 + rng.gen_range(-4.0..4.0f32),
                    rng.gen_range(21.0..33.0f32),
                ),
                // By a step in the still water.
                2 => (
                    -40.0 + rng.gen_range(-5.0..5.0f32),
                    FIXTURE_WATER_STEPS[rng.gen_range(0..FIXTURE_WATER_STEPS.len())]
                        + rng.gen_range(-4.0..4.0f32),
                ),
                _ => (rng.gen_range(-53.0..-27.0), rng.gen_range(-40.0..40.0)),
            };
            if !(x.abs() <= FIXTURE_HALF_X && z.abs() <= FIXTURE_HALF_Z) {
                continue;
            }
            let yaw: f32 = rng.gen_range(-PI..PI);
            let rides = |x: f32, z: f32, yaw: f32| {
                afloat_at(t, k, pose_at(x, 0.0, z, yaw)).map(|riding| riding.pos.y)
            };
            let got = rides(x, z, yaw);
            let steady = nudges.iter().all(|&(nx, nz, nyaw)| {
                match (got, rides(x + nx, z + nz, yaw + nyaw)) {
                    (Some(a), Some(b)) => (a - b).abs() <= FIXTURE_NEAR,
                    (None, None) => true,
                    _ => false,
                }
            });
            if !steady || got.is_some() == (floats % 2 == 0) {
                continue;
            }
            let said = got.map_or_else(|| "none".to_string(), |y| format!("{y:?}"));
            writeln!(out, "afloat {} {x:?} {z:?} {yaw:?} -> {said}", k.id).unwrap();
            floats += 1;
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
        let is_case =
            |l: &str| l.starts_with("step ") || l.starts_with("floor ") || l.starts_with("afloat ");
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
        let (mut flown, mut rowed, mut floors, mut floats) = (0, 0, 0, 0);
        for line in held.lines().filter(|l| is_case(l)) {
            let f: Vec<&str> = line.split_whitespace().collect();
            let k = w.kind(f[1]);
            match f[0] {
                "step" => {
                    assert!(
                        f.len() == 15 && f[10] == "->",
                        "a step line reads wrong: {line}"
                    );
                    let from = Pose {
                        pos: V(num(f[2]), num(f[3]), num(f[4])),
                        yaw: num(f[5]),
                    };
                    let dir = V(num(f[6]), num(f[7]), num(f[8]));
                    let got = step(t, k, from, dir, num(f[9]), DT);
                    let held = Pose {
                        pos: V(num(f[11]), num(f[12]), num(f[13])),
                        yaw: num(f[14]),
                    };
                    assert!(
                        same_pose(got, held),
                        "{line}\n  the step answers {got:?}. {STALE}"
                    );
                    match k.medium {
                        Medium::Air => flown += 1,
                        Medium::Water => rowed += 1,
                    }
                }
                "floor" => {
                    assert!(
                        f.len() == 8 && f[6] == "->",
                        "a floor line reads wrong: {line}"
                    );
                    let from = Pose {
                        pos: V(num(f[2]), num(f[3]), num(f[4])),
                        yaw: num(f[5]),
                    };
                    let got = hull_floor(t, k, from);
                    assert!(
                        (got - num(f[7])).abs() <= FIXTURE_NEAR,
                        "{line}\n  the floor is {got}. {STALE}"
                    );
                    floors += 1;
                }
                _ => {
                    assert!(
                        f.len() == 7 && f[5] == "->",
                        "an afloat line reads wrong: {line}"
                    );
                    let at = Pose {
                        pos: V(num(f[2]), 0.0, num(f[3])),
                        yaw: num(f[4]),
                    };
                    let got = afloat_at(t, k, at).map(|riding| riding.pos.y);
                    let same = match (got, f[6]) {
                        (None, "none") => true,
                        (Some(y), held) if held != "none" => (y - num(held)).abs() <= FIXTURE_NEAR,
                        _ => false,
                    };
                    assert!(same, "{line}\n  a boat rides at {got:?} there. {STALE}");
                    floats += 1;
                }
            }
        }
        assert_eq!(
            (flown, rowed, floors, floats),
            (
                FIXTURE_STEPS + FIXTURE_WALL_CASES,
                FIXTURE_BOAT_STEPS,
                FIXTURE_FLOORS,
                FIXTURE_FLOATS
            ),
            "the file holds too few cases. {STALE}"
        );
    }
}
