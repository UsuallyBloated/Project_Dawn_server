//! The vehicle soak: random voyages through the real vehicle steps
//! (`tick/vehicles.rs`: `apply_vehicle_requests`, `step_vehicles`,
//! `relay_vehicles`), the real message handler and the real body step, held
//! to the rules of where a vehicle may be, who may be aboard one and where
//! anyone who leaves one is put (the client repo's docs/design/vehicles.md,
//! sections 3.4 to 3.8 and its exploit table).
//!
//! A voyage is built from bytes: a small basin round the town (fields, hills,
//! crags with cliffs, pits under a lake, columns, crates, thin walls, decks
//! and bridges), four players beside the town's middle, each with a deed
//! (two of them a two-seater's) and one a GM, and a mob that hunts whoever
//! the bytes say. Then the
//! players do what players and the world do, in any order: steer, use their
//! deed, ask for a seat (a real vehicle or a made-up one, any seat number),
//! ask to get off, send what a seat refuses, get hurt, die and come back,
//! lose their deed, quit and come back, drop their link, get ported to
//! beside a vehicle, take to the air as a GM. Now and then the soak puts a
//! vehicle of a kind of its own under one of them: a long tall hull that
//! turns slowly, and a thin one at the fastest a kind may be.
//!
//! Left to the bytes alone a hull seldom meets anything, so half the solids
//! stand beside the town's middle, where the players begin, and a helm is
//! now and then given a mission: flat out and level into the nearest solid,
//! or up over a point of it and down onto it. A seat is now and then asked
//! for from the far side of the solid nearest the vehicle, and now and then
//! the asker is struck down between the message and the step (a tick applies
//! its swings and casts before its vehicle requests).
//!
//! Every tick:
//!
//! * a vehicle's pose is one an air vehicle may have (every hull circle over
//!   flyable cells, on or over its floor, no solid in it), under its ceiling
//!   and the zone's; it moved no further than its kind's speed, turned no
//!   more than its kind's turn rate, and climbed no more than its speed and
//!   the ground allow; no part of its hull's inner half crossed a solid on
//!   the way; with nobody at the helm, or a driver the server has not heard
//!   from, it did not move;
//! * seats and bodies agree: everyone aboard is in exactly one seat of a
//!   vehicle that exists and holds them there, stands where that seat is,
//!   neither falls, swims nor sits, is hurt by nothing, and would be saved
//!   on a spot a body may be set down on;
//! * a seat is taken only by the living, on the ground, out of a fight and
//!   past the wait, within the kind's reach of the hull along a clear run,
//!   on a vehicle not moving faster than a run; a vehicle appears only under
//!   its owner, on a spot a body could be set down on, with its owner at the
//!   helm;
//! * nobody leaves a seat without a cause, and whoever leaves is on the
//!   ground at a spot the soak's own reading calls a landing spot (dry, bare,
//!   landable, room for a body): under the vehicle when they got off (and
//!   then it was low), at the vehicle's set-down spot when it ended; unhurt,
//!   but for an owner whose deed went while they rode, who pays what the
//!   height costs and nothing else;
//! * a vehicle is its owner's deed: one a player, gone with its owner, its
//!   deed, or its park time empty; put away by an owner aboard it only
//!   when low, unless someone else has the helm;
//! * from a seat, a swing, a cast, a skill, a drop, a loot, a bind and a sit
//!   come to nothing, a passenger's Moves steer nothing, and the handler
//!   seats and moves nobody.
//!
//! `cargo +nightly fuzz run vehicle_voyage` is the coverage-guided run.

use super::*;
use crate::world::aoi::{self, AoiGrid};
use crate::world::entity::Entity;
use crate::world::tick::{
    apply_vehicle_requests, relay_vehicles, set_down_the_dying, step_vehicles, summon_kind,
    VehicleParts, VehicleRequest,
};
use crate::world::vehicles::{self as rules, Pose, Vehicle, VehicleKind, HELM};
use crate::world::{
    VEHICLE_CHANGE_COOLDOWN, VEHICLE_COMBAT_LOCKOUT, VEHICLE_LAND_HEIGHT, VEHICLE_MAX_HEIGHT,
};
use protocol::world::{EntityId, SlotRef, ANY_SEAT, VEHICLE_ID_BASE};
use renet::ClientId;
use std::collections::HashSet;
use std::sync::OnceLock;

/// How long a voyage runs: 45 seconds, room for a fight's lockout to pass, a
/// vehicle to be flown across the basin and back, and a parked one to go.
const MAX_VOYAGE_TICKS: u32 = 900;
/// How many players a voyage has.
const N: usize = 4;
/// The players, and the deed each may hold: two of them a two-seater's.
const WHO: [ClientId; N] = [1, 2, 3, 4];
const DEEDS: [&str; N] = [
    "res://data/loot/items/griffon_feather.tres",
    "res://data/loot/items/gyrocopter_key.tres",
    "res://data/loot/items/clockwork_ornithopter_key.tres",
    "res://data/loot/items/gyrocopter_key.tres",
];
/// The first player holds a second deed as well, in the next slot: one
/// vehicle a player, however many deeds they carry. It is the two-seater's,
/// which waits where it is left: stepped down from, it is a vehicle of
/// theirs standing empty while they hold another deed.
const SECOND_DEED: &str = "res://data/loot/items/gyrocopter_key.tres";
/// Rounding, metres.
const EPS: f32 = 1e-3;
/// How much higher than a tick's reach a step may lift a hull (the vehicle
/// rule's own slack for ground read on a slope), metres.
const RISE: f32 = 0.05;

/// Two kinds no deed names, for the soak alone: a long, tall hull that turns
/// slowly and carries four, and a hull as thin as a body at the fastest a
/// kind may be (four sweep pieces a tick: what a thin wall would be crossed
/// by, if anything were).
const SOAK_KINDS: &str = r#"
[[vehicle]]
id = "soak_barge"
name = "Soak Barge"
medium = "air"
speed = 10.0
turn_rate = 1.0
top = 6.0
boarding_reach = 4.0
park_secs = 5
hull = [[0.0, -3.0, 1.6], [0.0, 0.0, 1.6], [0.0, 3.0, 1.6]]
seats = [[0.0, 0.5, -3.0], [0.8, 0.5, 0.0], [-0.8, 0.5, 0.0], [0.0, 0.5, 3.0]]

[[vehicle]]
id = "soak_dart"
name = "Soak Dart"
medium = "air"
speed = 40.0
turn_rate = 20.0
top = 2.0
boarding_reach = 1.0
park_secs = 0
hull = [[0.0, 0.0, 0.4]]
seats = [[0.0, 0.0, 0.0]]
"#;

/// `PD_SOAK_TRACE=1` prints every vehicle's pose and its helm's steering
/// after each step: for replaying one voyage (`PD_SOAK_VOYAGE_HEX`).
fn trace() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("PD_SOAK_TRACE").is_some())
}

fn soak_kinds() -> &'static [VehicleKind] {
    static KINDS: OnceLock<Vec<VehicleKind>> = OnceLock::new();
    KINDS.get_or_init(|| rules::parse(SOAK_KINDS).unwrap_or_default())
}

/// What the voyages did, so the test can require that they reached the rules.
#[derive(Debug, Default, Clone, Copy)]
pub struct VoyageReport {
    pub ticks: u64,
    /// Vehicles that appeared under their owners.
    pub summons: u64,
    /// Seats taken from the ground on a vehicle already there.
    pub boards: u64,
    /// Moves from one seat to another.
    pub seat_moves: u64,
    /// Bodies that got off where the vehicle was low.
    pub disembarks: u64,
    /// Vehicles ended: by their deed used again, by the deed's loss, by
    /// their owner's leaving, by standing empty.
    pub put_away: u64,
    /// Put away low by an owner aboard with nobody at the helm.
    pub put_away_helm_empty: u64,
    pub deed_lost: u64,
    pub owner_gone: u64,
    pub idle: u64,
    /// Bodies set down by a vehicle's ending.
    pub set_down: u64,
    /// Owners who paid for the height when their deed went.
    pub fell: u64,
    /// Ticks a vehicle moved, and ticks one asked to move was held or turned
    /// aside.
    pub flown: u64,
    pub held: u64,
    /// Ticks someone not at the helm was aboard a vehicle that moved.
    pub carried: u64,
    /// Ticks a vehicle was too high to get off.
    pub high: u64,
    /// Ticks one of the soak's own kinds moved.
    pub long_hulls: u64,
    /// Ticks a vehicle was over water.
    pub over_water: u64,
    /// Bodies a port, a death and a quit took out of a seat.
    pub ported_off: u64,
    pub died_aboard: u64,
    pub quit_aboard: u64,
    /// What a seat refused.
    pub refused: u64,
    /// Seats asked for and not given.
    pub turned_away: u64,
    /// Ticks a helm flew flat out at a solid, and ticks one asked its vehicle
    /// down onto one.
    pub rammed: u64,
    pub perched: u64,
    /// Seats asked for from the far side of a solid.
    pub across: u64,
    /// Askers struck down between their message and the step.
    pub struck: u64,
}

impl VoyageReport {
    pub fn add(&mut self, o: &VoyageReport) {
        self.ticks += o.ticks;
        self.summons += o.summons;
        self.boards += o.boards;
        self.seat_moves += o.seat_moves;
        self.disembarks += o.disembarks;
        self.put_away += o.put_away;
        self.put_away_helm_empty += o.put_away_helm_empty;
        self.deed_lost += o.deed_lost;
        self.owner_gone += o.owner_gone;
        self.idle += o.idle;
        self.set_down += o.set_down;
        self.fell += o.fell;
        self.flown += o.flown;
        self.held += o.held;
        self.carried += o.carried;
        self.high += o.high;
        self.long_hulls += o.long_hulls;
        self.over_water += o.over_water;
        self.ported_off += o.ported_off;
        self.died_aboard += o.died_aboard;
        self.quit_aboard += o.quit_aboard;
        self.refused += o.refused;
        self.turned_away += o.turned_away;
        self.rammed += o.rammed;
        self.perched += o.perched;
        self.across += o.across;
        self.struck += o.struck;
    }
}

fn idx(cid: ClientId) -> usize {
    (cid as usize).saturating_sub(1).min(WHO.len() - 1)
}

/// Put a player's deeds in their bags: their own in the first slot, and the
/// first player's second one in the next.
fn give_deeds(conn: &mut PerConnection, who: usize) {
    let _ = conn.inventory.add_item(DEEDS[who], 1);
    if who == 0 {
        let _ = conn.inventory.add_item(SECOND_DEED, 1);
    }
}

/// A basin round the town: a grid of eight to fourteen cells of 5 or 10 m,
/// centred on the origin (the flight map and the landable ground are read
/// from there), flat round its middle, shaped one of five ways further out,
/// with solids on it and, where it has pits, a lake over them.
fn draw_basin(u: &mut arbitrary::Unstructured) -> arbitrary::Result<Terrain> {
    let half = u.int_in_range(4..=7usize)?;
    let grid = half * 2;
    let cell = *u.choose(&[5.0f32, 10.0])?;
    let style = u.int_in_range(0..=4u8)?;
    let n = grid + 1;
    let mut heights = Vec::with_capacity(n * n);
    for iz in 0..n {
        for ix in 0..n {
            let town = ix.abs_diff(half) <= 1 && iz.abs_diff(half) <= 1;
            heights.push(if town {
                0.0
            } else {
                match style {
                    // A field.
                    0 => 0.0,
                    // Rolling ground, up to 17 degrees between neighbours.
                    1 => f32::from(u.int_in_range(0..=6u8)?) * cell * 0.05,
                    // Crags and mesas: cliffs no foot climbs.
                    2 => {
                        if u.ratio(1u8, 5u8)? {
                            cell * f32::from(u.int_in_range(3..=10u8)?)
                        } else {
                            0.0
                        }
                    }
                    // Pits, which the lake fills.
                    3 => {
                        if u.ratio(1u8, 4u8)? {
                            -f32::from(u.int_in_range(3..=8u8)?)
                        } else {
                            0.0
                        }
                    }
                    // Anything.
                    _ => f32::from(u.int_in_range(-12..=40i8)?) * 0.5,
                }
            });
        }
    }
    let terrain = Terrain::from_heights(grid, cell, [0.0, 0.0, 0.0], -40.0, heights)
        .map_err(|_| arbitrary::Error::IncorrectFormat)?;
    let obstacles = draw_scenery(u, &terrain)?;
    let terrain = terrain.with_obstacles(Arc::new(obstacles));
    if !u.ratio(1u8, 2u8)? {
        return Ok(terrain);
    }
    // A lake over every bit of ground lower than a little under the town's.
    let extent = grid as f32 * cell;
    let water = Water {
        name: "the soak's lake".into(),
        center: [0.0, 0.0],
        level: *u.choose(&[-0.5f32, -1.0, -2.5])?,
        radius: extent * 4.0 + 100.0,
    };
    let waters = Waters::new(vec![water]).map_err(|_| arbitrary::Error::IncorrectFormat)?;
    let terrain = terrain.with_waters(Arc::new(waters));
    let dry = tops_out_of_the_water(&terrain);
    Ok(terrain.with_obstacles(Arc::new(dry)))
}

/// Up to eight solids anywhere on the basin: columns and towers (walls from
/// the ground up, some taller than a vehicle flies over in a tick), crates
/// and houses (their tops floors), thin walls, and decks and bridges with
/// room under them for some hulls and not for others.
fn draw_scenery(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
) -> arbitrary::Result<Obstacles> {
    let count = *u.choose(&[0usize, 1, 2, 3, 5, 8])?;
    let mut prisms = Vec::with_capacity(count);
    for _ in 0..count {
        // Half of them beside the town's middle, where the players begin and
        // most vehicles appear, and small: something to board across, to fly
        // into, to come down on.
        let near = u.ratio(1u8, 2u8)?;
        let (cx, cz) = if near {
            let angle = f32::from(u.int_in_range(0..=15u8)?) * std::f32::consts::TAU / 16.0;
            let off = *u.choose(&[4.0f32, 6.0, 9.0, 13.0, 18.0])?;
            (angle.cos() * off, angle.sin() * off)
        } else {
            draw_point(u, terrain)?
        };
        let most = if near { 4u8 } else { 16 };
        let size = f32::from(u.int_in_range(1..=most)?) * 0.5;
        let depth = f32::from(u.int_in_range(1..=most)?) * 0.5;
        let (x0, z0, x1, z1) = (cx - size, cz - depth, cx + size, cz + depth);
        let (low, high) = ground_under(terrain, x0, z0, x1, z1);
        match u.int_in_range(0..=6u8)? {
            // A column or a tower.
            0 => {
                let rise = *u.choose(&[3.0f32, 8.0, 20.0, 60.0])?;
                prisms.push(Prism::rect(x0, z0, x1, z1, low - 1.0, high + rise));
            }
            1 => {
                let rise = *u.choose(&[3.0f32, 8.0, 20.0])?;
                prisms.push(Prism::round(
                    cx,
                    cz,
                    size.min(3.0),
                    u.int_in_range(3..=8usize)?,
                    low - 1.0,
                    high + rise,
                ));
            }
            // A thin wall, either way round.
            2 => {
                let rise = *u.choose(&[2.0f32, 4.0, 9.0])?;
                let (wx, wz) = if u.ratio(1u8, 2u8)? {
                    (0.15, depth.max(2.0))
                } else {
                    (size.max(2.0), 0.15)
                };
                prisms.push(Prism::rect(
                    cx - wx,
                    cz - wz,
                    cx + wx,
                    cz + wz,
                    low - 1.0,
                    high + rise,
                ));
            }
            // A crate or a house: a floor on top.
            3 | 4 => {
                let rise = *u.choose(&[0.4f32, 1.0, 2.6, 5.0, 9.0])?;
                let mut block = Prism::rect(x0, z0, x1, z1, low - 1.0, high + rise);
                block.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                prisms.push(block);
            }
            // A deck or a bridge: a slab with room under it.
            _ => {
                let under = *u.choose(&[2.05f32, 2.7, 4.0, 6.5, 12.0])?;
                let mut slab = Prism::rect(x0, z0, x1, z1, high + under, high + under + 0.3);
                slab.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                prisms.push(slab);
            }
        }
    }
    Ok(Obstacles::from_prisms(&prisms).unwrap_or_else(|_| Obstacles::empty()))
}

/// A helm's steering: mostly a compass heading at a pace with a climb or a
/// dive in it and a facing of its own; now and then any direction at all.
fn draw_steer(u: &mut arbitrary::Unstructured) -> arbitrary::Result<(Vec3, f32)> {
    if u.ratio(1u8, 8u8)? {
        return Ok((draw_direction(u)?, draw_facing(u)?.0));
    }
    let heading = f32::from(u.int_in_range(0..=15u8)?) * std::f32::consts::TAU / 16.0;
    let pace = *u.choose(&[0.0f32, 0.3, 1.0, 1.0])?;
    let lift = *u.choose(&[-1.0f32, -0.4, 0.0, 0.0, 0.4, 1.0])?;
    let facing = f32::from(u.int_in_range(-8..=7i8)?) * std::f32::consts::TAU / 16.0;
    Ok((
        Vec3 {
            x: heading.cos() * pace,
            y: lift,
            z: heading.sin() * pace,
        },
        facing,
    ))
}

/// A solid as the box round its outline.
#[derive(Clone, Copy)]
struct Solid {
    cx: f32,
    cz: f32,
    half_x: f32,
    half_z: f32,
    top: f32,
}

impl Solid {
    /// How far the box reaches from its middle along a direction.
    fn reach_along(&self, ux: f32, uz: f32) -> f32 {
        let tx = if ux.abs() > 1e-3 {
            self.half_x / ux.abs()
        } else {
            f32::INFINITY
        };
        let tz = if uz.abs() > 1e-3 {
            self.half_z / uz.abs()
        } else {
            f32::INFINITY
        };
        tx.min(tz).min(self.half_x.hypot(self.half_z))
    }
}

/// The solid whose middle is nearest `(x, z)`, if the ground has one.
fn nearest_solid(terrain: &Terrain, x: f32, z: f32) -> Option<Solid> {
    let obstacles = terrain.obstacles();
    (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .map(|p| {
            let (x0, x1) = p
                .corners
                .iter()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), c| {
                    (a.min(c.x), b.max(c.x))
                });
            let (z0, z1) = p
                .corners
                .iter()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), c| {
                    (a.min(c.z), b.max(c.z))
                });
            Solid {
                cx: (x0 + x1) / 2.0,
                cz: (z0 + z1) / 2.0,
                half_x: (x1 - x0) / 2.0,
                half_z: (z1 - z0) / 2.0,
                top: p.top,
            }
        })
        .min_by(|a, b| {
            let da = (a.cx - x).powi(2) + (a.cz - z).powi(2);
            let db = (b.cx - x).powi(2) + (b.cz - z).powi(2);
            da.total_cmp(&db)
        })
}

/// What is wrong with a pose no air vehicle may have, for a failure's
/// message: which of the three things `air_pose_ok` asks, and the solids
/// near it.
fn why_no_pose(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> String {
    let map = terrain.flight_map();
    let mut out = String::new();
    for c in &kind.hull {
        let (x, z) = circle_at(pose, c.x, c.z);
        if !map.flyable(x, z) {
            out += &format!("the circle at ({x:.2}, {z:.2}) is over cells nobody flies over; ");
        }
    }
    let floor = rules::hull_floor(terrain, kind, pose);
    if floor > pose.pos.y + 1e-3 {
        out += &format!("its floor is {floor:.3}, over its base; ");
    }
    if !rules::hull_clear_of_solids(terrain, kind, pose) {
        out += "a solid stands in its hull; ";
    }
    let obstacles = terrain.obstacles();
    for p in (0..obstacles.len()).filter_map(|i| obstacles.prism(i)) {
        let near = p
            .corners
            .iter()
            .any(|c| (c.x - pose.pos.x).abs() < 12.0 && (c.z - pose.pos.z).abs() < 12.0);
        if near {
            out += &format!(
                "solid {:?} from {:.2} to {:.2} flags {}; ",
                p.corners.iter().map(|c| (c.x, c.z)).collect::<Vec<_>>(),
                p.base,
                p.top,
                p.flags
            );
        }
    }
    out
}

/// A course flown at something: what a helm on a mission sends is worked out
/// each tick from where its vehicle is.
#[derive(Clone, Copy)]
struct Mission {
    plan: Plan,
    /// The point flown at.
    x: f32,
    z: f32,
    /// The facing held on the way.
    yaw: f32,
    ticks: u32,
}

#[derive(Clone, Copy)]
enum Plan {
    /// Level and flat out at the point: into whatever stands there.
    Ram,
    /// Up to `over`, across to over the point, then down onto it.
    Perch { over: f32 },
}

/// A hull circle's middle in the world, worked out here and not read from
/// the pose: the vehicle's frame is Godot's (-z ahead, +x to its right).
fn circle_at(pose: Pose, lx: f32, lz: f32) -> (f32, f32) {
    let (sin, cos) = pose.yaw.sin_cos();
    (
        pose.pos.x + lx * cos + lz * sin,
        pose.pos.z - lx * sin + lz * cos,
    )
}

/// How far a body at `at` is from the nearest part of a hull, in three
/// dimensions: what a kind's boarding reach is measured against.
fn hull_gap(kind: &VehicleKind, pose: Pose, at: Vec3f) -> f32 {
    kind.hull
        .iter()
        .map(|c| {
            let (x, z) = circle_at(pose, c.x, c.z);
            let flat = (((at.x - x).powi(2) + (at.z - z).powi(2)).sqrt() - c.r).max(0.0);
            let up = at.y - pose.pos.y;
            (flat * flat + up * up).sqrt()
        })
        .fold(f32::INFINITY, f32::min)
}

/// Whether a body may be set down at `p`, by the soak's own reading of the
/// design: on the ground, dry, bare (no standable top over the ground
/// there), room for a body, and ground a foot reaches from the town.
fn is_landing(terrain: &Terrain, p: Vec3f) -> bool {
    let ground = terrain.ground(p.x, p.z);
    (p.y - ground).abs() <= EPS
        && terrain.water_level(p.x, p.z).is_none()
        && terrain
            .obstacles()
            .stand_top(P2::new(p.x, p.z), f32::MAX)
            .is_none_or(|top| top <= ground)
        && terrain
            .obstacles()
            .is_free_at(P2::new(p.x, p.z), BODY_RADIUS, Span::on_foot(ground))
        && terrain.flight_map().landable(p.x, p.z)
}

/// The highest floor under a hull's sample points, as the design has it: the
/// ground, a standable top at or under the hull's base, or the water's
/// surface.
fn floor_under(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> f32 {
    let mut floor = f32::NEG_INFINITY;
    for c in &kind.hull {
        let (x, z) = circle_at(pose, c.x, c.z);
        for (sx, sz) in [
            (x, z),
            (x + c.r, z),
            (x - c.r, z),
            (x, z + c.r),
            (x, z - c.r),
        ] {
            let ground = terrain.ground(sx, sz);
            let top = tops_over(terrain, sx, sz)
                .into_iter()
                .filter(|t| *t <= pose.pos.y && *t > ground)
                .fold(ground, f32::max);
            floor = floor.max(
                terrain
                    .water_level(sx, sz)
                    .map_or(top, |level| top.max(level)),
            );
        }
    }
    floor
}

/// A vehicle as it was at some point of a tick.
#[derive(Clone)]
struct VehicleWas {
    kind: &'static VehicleKind,
    owner: ClientId,
    deed: &'static str,
    pose: Pose,
    set_down: Vec3f,
    speed_now: f32,
}

/// A player as they were at some point of a tick.
#[derive(Clone, Copy)]
struct ClientWas {
    aboard: Option<(EntityId, u8)>,
    pos: Vec3f,
    hp: f32,
    alive: bool,
    flying: bool,
    airborne: bool,
    swimming: bool,
    hunted: bool,
    /// Whether a vehicle step now would take this player's last Move.
    fresh: bool,
}

struct Voyage {
    server: renet::RenetServer,
    connections: HashMap<ClientId, PerConnection>,
    enemies: HashMap<EntityId, Entity>,
    vehicles: HashMap<EntityId, Vehicle>,
    aoi: AoiGrid,
    terrain: Terrain,
    started: Instant,
    tick: u32,
    mob: EntityId,
    sequence: [u32; N],
    /// What each player keeps sending: a direction, a facing, and for how
    /// many more ticks.
    course: [Option<(Vec3, f32, u32)>; N],
    /// A mission flown instead of the course, while its player is at a helm.
    mission: [Option<Mission>; N],
    /// What this tick's messages asked of the vehicle step.
    requests: Vec<VehicleRequest>,
    asked_off: [bool; N],
    used_deed: [bool; N],
    /// One of the soak's own kinds, to be put under a player this tick.
    soak_summons: Vec<(ClientId, &'static VehicleKind)>,
    /// Where a player who left the world was saved.
    saved: [Option<Vec3f>; N],
    /// The soak's own books: when it last hurt each player, when each last
    /// changed seat in a way the wait counts, and since when each vehicle
    /// has stood empty.
    hurt_at: [Option<u32>; N],
    changed_at: [Option<u32>; N],
    empty_at: HashMap<EntityId, u32>,
    report: VoyageReport,
}

impl Voyage {
    fn now(&self) -> Instant {
        self.started + TICK_DT * self.tick
    }

    fn secs(ticks: u32) -> f32 {
        ticks as f32 * TICK_DT.as_secs_f32()
    }

    fn in_world(&self) -> Vec<ClientId> {
        WHO.iter()
            .copied()
            .filter(|c| self.connections.contains_key(c))
            .collect()
    }

    /// Every vehicle's id, oldest first: the bytes pick by place in this
    /// list, so a voyage replays whatever order the map keeps them in.
    fn vehicle_ids(&self) -> Vec<EntityId> {
        let mut ids: Vec<EntityId> = self.vehicles.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    fn what(&self) -> String {
        let mut out = format!("tick {}:", self.tick);
        for id in self.vehicle_ids() {
            if let Some(v) = self.vehicles.get(&id) {
                out += &format!(
                    "\n  vehicle {id} ({}) of {} at {:?}, seats {:?}, set-down {:?}",
                    v.kind.id, v.owner, v.pose, v.seats, v.set_down
                );
            }
        }
        for cid in WHO {
            if let Some(c) = self.connections.get(&cid) {
                out += &format!(
                    "\n  player {cid} at {:?}, hp {}, aboard {:?}",
                    c.pos,
                    c.hp,
                    c.aboard.map(|a| (a.vehicle, a.seat))
                );
            }
        }
        out += &format!(
            "\non {} with {} solids and {} waters",
            self.terrain.describe(),
            self.terrain.obstacles().len(),
            self.terrain.waters().list().len()
        );
        out
    }

    fn join(&mut self, cid: ClientId, at: Vec3f) {
        let mut spawn = spawn();
        spawn.char_id = cid as i64;
        spawn.account_id = cid as i64;
        spawn.name = format!("Soak{cid}");
        let mut conn = PerConnection::from_spawn(spawn, self.now());
        conn.ready = true;
        conn.in_world = true;
        conn.is_gm = cid == WHO[0];
        let dest = self.terrain.obstacles().place(&self.terrain, at);
        conn.teleport_to(dest);
        give_deeds(&mut conn, idx(cid));
        let p = conn.aoi_pos();
        conn.aoi_cell = aoi::cell_for(p.x, p.z);
        self.aoi.insert(cid as EntityId, conn.aoi_cell);
        self.connections.insert(cid, conn);
    }

    /// One client message through the real handler, and what it asks of the
    /// steps that follow queued as the tick's intake queues it.
    fn hear(&mut self, cid: ClientId, msg: ClientWorldMsg) {
        let now = self.now();
        let terrain = &self.terrain;
        let Some(conn) = self.connections.get_mut(&cid) else {
            return;
        };
        let at = conn.pos;
        let aboard = conn.aboard.map(|a| (a.vehicle, a.seat));
        let no_seat_for_it = matches!(
            msg,
            ClientWorldMsg::DropItem { .. }
                | ClientWorldMsg::LootItem { .. }
                | ClientWorldMsg::LootAll { .. }
                | ClientWorldMsg::LootToCursor { .. }
                | ClientWorldMsg::BindAtCurrentLocation
                | ClientWorldMsg::Sit
                | ClientWorldMsg::Attack { .. }
                | ClientWorldMsg::CastStartBroadcast { .. }
                | ClientWorldMsg::CastSpell { .. }
                | ClientWorldMsg::UseSkill { .. }
                | ClientWorldMsg::DevFling { .. }
        );
        let asks_for_a_seat = matches!(msg, ClientWorldMsg::Board { .. });
        let outcome = handlers::handle_message(&mut self.server, conn, cid, msg, now);
        // The handler stores what was asked: it moves nobody and seats nobody.
        let pos = conn.pos;
        assert!(
            pos.x == at.x && pos.y == at.y && pos.z == at.z,
            "a message moved player {cid} from {at:?} to {pos:?}"
        );
        assert_eq!(
            conn.aboard.map(|a| (a.vehicle, a.seat)),
            aboard,
            "a message changed player {cid}'s seat"
        );
        if let Some((_, seat)) = aboard {
            assert!(!conn.is_flying(), "player {cid} took off from a seat");
            assert!(!conn.is_sitting, "player {cid} sat down in a seat");
            let d = conn.latest_direction;
            if seat == HELM {
                assert!(
                    d.length() <= 1.0 + 1e-5,
                    "a helm's direction of {d:?} was stored"
                );
            } else {
                assert!(
                    d.x == 0.0 && d.y == 0.0 && d.z == 0.0,
                    "a passenger's direction of {d:?} was stored"
                );
            }
            if no_seat_for_it {
                assert!(
                    matches!(outcome, handlers::Outcome::Continue),
                    "a seat let something through that it refuses"
                );
                self.report.refused += 1;
            }
        }
        match outcome {
            handlers::Outcome::BoardIntent {
                requester,
                vehicle,
                seat,
            } => {
                assert!(asks_for_a_seat);
                self.requests.push(VehicleRequest::Board {
                    cid: requester,
                    vehicle,
                    seat,
                });
            }
            handlers::Outcome::DisembarkIntent { requester } => {
                self.requests
                    .push(VehicleRequest::Disembark { cid: requester });
                self.asked_off[idx(requester)] = true;
            }
            // The consumable step (tick/inventory_ops.rs): a deed in the slot
            // asks the vehicle step, and nothing leaves the slot.
            handlers::Outcome::UseConsumableIntent { location, slot, .. } => {
                let item = conn
                    .inventory
                    .peek_at(&location, slot)
                    .and_then(|(path, _)| items::lookup(&path));
                if let Some(item) = item.filter(|i| i.vehicle().is_some()) {
                    self.requests.push(VehicleRequest::UseDeed { cid, item });
                    self.used_deed[idx(cid)] = true;
                }
            }
            handlers::Outcome::FlyIntent { speed, .. } => {
                assert!(aboard.is_none(), "a seat let a takeoff through");
                apply_fly(&mut self.server, cid, conn, terrain, speed);
            }
            handlers::Outcome::DevFlingIntent { height, .. } => {
                assert!(aboard.is_none(), "a seat let a fling through");
                apply_fling(&mut self.server, cid, conn, height);
            }
            _ => {}
        }
    }

    fn snapshot_vehicles(&self) -> HashMap<EntityId, VehicleWas> {
        self.vehicles
            .iter()
            .map(|(id, v)| {
                (
                    *id,
                    VehicleWas {
                        kind: v.kind,
                        owner: v.owner,
                        deed: v.deed,
                        pose: v.pose,
                        set_down: v.set_down,
                        speed_now: v.speed_now,
                    },
                )
            })
            .collect()
    }

    fn snapshot_clients(&self) -> HashMap<ClientId, ClientWas> {
        let now = self.now();
        let hunted_by = self.enemies.get(&self.mob);
        self.connections
            .iter()
            .map(|(cid, c)| {
                (
                    *cid,
                    ClientWas {
                        aboard: c.aboard.map(|a| (a.vehicle, a.seat)),
                        pos: c.pos,
                        hp: c.hp,
                        alive: c.hp > 0.0 && !c.death_processed,
                        flying: c.is_flying(),
                        airborne: c.vertical.airborne,
                        swimming: c.swimming,
                        hunted: hunted_by.is_some_and(|m| {
                            m.threat.contains_key(&(*cid as EntityId))
                                || m.target == Some(*cid as EntityId)
                        }),
                        fresh: c.linkdead_since.is_none()
                            && c.last_move_received.is_some_and(|t| {
                                now.saturating_duration_since(t) < STALE_MOVE_THRESHOLD
                            }),
                    },
                )
            })
            .collect()
    }

    /// The wait after a seat change, by the soak's book.
    fn waited(&self, who: usize) -> bool {
        self.changed_at[who].is_none_or(|t| {
            Self::secs(self.tick - t) + 1e-4 >= VEHICLE_CHANGE_COOLDOWN.as_secs_f32()
        })
    }

    /// Out of a fight, by the soak's book: not hurt inside the lockout.
    fn out_of_a_fight(&self, who: usize) -> bool {
        self.hurt_at[who].is_none_or(|t| {
            Self::secs(self.tick - t) + 1e-4 >= VEHICLE_COMBAT_LOCKOUT.as_secs_f32()
        })
    }

    /// A body that left a vehicle: on the ground, at a landing spot, at `at`.
    fn judge_set_down(&self, cid: ClientId, at: Vec3f, why: &str) {
        let Some(conn) = self.connections.get(&cid) else {
            return;
        };
        let p = conn.pos;
        assert!(
            is_landing(&self.terrain, p),
            "player {cid} was put at {p:?}, which is no place to set a body down ({why}), {}",
            self.what()
        );
        assert!(
            (p.x - at.x).abs() <= EPS && (p.z - at.z).abs() <= EPS,
            "player {cid} was put at {p:?}, not at {at:?} ({why}), {}",
            self.what()
        );
        assert!(
            !conn.vertical.airborne && !conn.is_flying(),
            "player {cid} was left in the air ({why}), {}",
            self.what()
        );
    }

    /// The rules of the requests' half of a tick: who took a seat, who
    /// changed seat, who left, which vehicles were put away.
    fn judge_requests(
        &mut self,
        was_v: &HashMap<EntityId, VehicleWas>,
        was_c: &HashMap<ClientId, ClientWas>,
        asked_off: [bool; N],
        used_deed: [bool; N],
        soak_summoned: [bool; N],
        boarded_by_others: &HashSet<EntityId>,
    ) {
        let terrain = &self.terrain;
        let mut changed: Vec<usize> = Vec::new();
        for cid in WHO {
            let (Some(was), Some(conn)) = (was_c.get(&cid), self.connections.get(&cid)) else {
                continue;
            };
            let who = idx(cid);
            let now_aboard = conn.aboard.map(|a| (a.vehicle, a.seat));
            match (was.aboard, now_aboard) {
                (None, None) => {}
                (Some(a), Some(b)) if a == b => {}
                (None, Some((vid, seat))) => {
                    // A seat taken from the ground.
                    assert!(
                        was.alive && !was.flying && !was.airborne && !was.swimming && !was.hunted,
                        "player {cid} took a seat dead, flying, falling, swimming or hunted, {}",
                        self.what()
                    );
                    assert!(
                        self.out_of_a_fight(who),
                        "player {cid} took a seat in a fight, {}",
                        self.what()
                    );
                    assert!(
                        self.waited(who),
                        "player {cid} took a seat inside the wait, {}",
                        self.what()
                    );
                    let Some(vehicle) = self.vehicles.get(&vid) else {
                        panic!(
                            "player {cid} is aboard a vehicle that is not there, {}",
                            self.what()
                        );
                    };
                    match was_v.get(&vid) {
                        None => {
                            // Summoned under them.
                            assert!(
                                vehicle.owner == cid && seat == HELM,
                                "a new vehicle seated someone not its owner at its helm, {}",
                                self.what()
                            );
                            assert!(
                                conn.inventory.holds(vehicle.deed)
                                    && (used_deed[who] || soak_summoned[who]),
                                "a vehicle appeared with no deed used, {}",
                                self.what()
                            );
                            let under = Vec3f {
                                y: terrain.ground(was.pos.x, was.pos.z),
                                ..was.pos
                            };
                            assert!(
                                is_landing(terrain, under),
                                "a vehicle appeared over {under:?}, where nobody may be set down, {}",
                                self.what()
                            );
                            assert!(
                                (vehicle.pose.pos.x - was.pos.x).abs() <= EPS
                                    && (vehicle.pose.pos.z - was.pos.z).abs() <= EPS,
                                "a vehicle appeared away from its owner, {}",
                                self.what()
                            );
                            self.report.summons += 1;
                        }
                        Some(v) => {
                            // Boarded: in reach of the hull as it was when the
                            // tick began, or as it is (its driver stepping
                            // down in the same tick settles it first).
                            let reach = |pose: Pose| {
                                hull_gap(v.kind, pose, was.pos) <= v.kind.boarding_reach + EPS
                            };
                            assert!(
                                reach(v.pose) || reach(vehicle.pose),
                                "player {cid} took a seat from {:.2} m off (the reach is {}), {}",
                                hull_gap(v.kind, v.pose, was.pos),
                                v.kind.boarding_reach,
                                self.what()
                            );
                            let clear = |pose: Pose| {
                                v.kind.hull.iter().any(|c| {
                                    let (x, z) = circle_at(pose, c.x, c.z);
                                    terrain.obstacles().run_clear_at(
                                        P2::of(was.pos),
                                        P2::new(x, z),
                                        BODY_RADIUS,
                                        Span::on_foot(was.pos.y),
                                    )
                                })
                            };
                            assert!(
                                clear(v.pose) || clear(vehicle.pose),
                                "player {cid} took a seat through a wall, {}",
                                self.what()
                            );
                            assert!(
                                v.speed_now <= RUN_SPEED + EPS || vehicle.speed_now == 0.0,
                                "player {cid} boarded a vehicle moving at {} m/s, {}",
                                v.speed_now,
                                self.what()
                            );
                            self.report.boards += 1;
                        }
                    }
                    changed.push(who);
                }
                (Some((v0, _)), Some((v1, _))) => {
                    assert!(
                        v0 == v1,
                        "player {cid} went from one vehicle to another without the ground, {}",
                        self.what()
                    );
                    assert!(
                        self.waited(who),
                        "player {cid} changed seat inside the wait, {}",
                        self.what()
                    );
                    self.report.seat_moves += 1;
                    changed.push(who);
                }
                (Some((vid, _)), None) => {
                    let Some(v) = was_v.get(&vid) else {
                        panic!("player {cid} was aboard nothing, {}", self.what());
                    };
                    let height = v.pose.pos.y - floor_under(terrain, v.kind, v.pose);
                    assert!(
                        (conn.hp - was.hp).abs() <= 1e-4,
                        "player {cid} was hurt leaving a vehicle, {}",
                        self.what()
                    );
                    if self.vehicles.contains_key(&vid) {
                        // Got off.
                        assert!(
                            asked_off[who],
                            "player {cid} left a seat nobody asked them out of, {}",
                            self.what()
                        );
                        assert!(
                            height <= VEHICLE_LAND_HEIGHT + EPS,
                            "player {cid} got off {height:.2} m up, {}",
                            self.what()
                        );
                        self.judge_set_down(cid, v.pose.pos, "got off");
                        self.report.disembarks += 1;
                    } else {
                        // Put away under them by its owner's deed.
                        assert!(
                            used_deed[idx(v.owner)],
                            "a vehicle went with nobody's deed used, {}",
                            self.what()
                        );
                        // An owner lands what is theirs to fly: aboard it,
                        // with the helm their own or empty. (Judged from how
                        // the tick began, so not when someone else asked for
                        // a seat aboard it in the same tick: the helm may
                        // have been theirs by the time the deed was used.)
                        let owner_aboard = was_c
                            .get(&v.owner)
                            .is_some_and(|o| o.aboard.is_some_and(|(at, _)| at == vid));
                        let helm = was_c
                            .iter()
                            .find(|(_, c)| c.aboard == Some((vid, HELM)))
                            .map(|(at_helm, _)| *at_helm);
                        if owner_aboard
                            && helm.is_none_or(|at_helm| at_helm == v.owner)
                            && !boarded_by_others.contains(&vid)
                        {
                            assert!(
                                height <= VEHICLE_LAND_HEIGHT + EPS,
                                "a vehicle its owner could fly was put away {height:.2} m up, {}",
                                self.what()
                            );
                            if helm.is_none() {
                                self.report.put_away_helm_empty += 1;
                            }
                        }
                        // (Someone who stepped down in the same tick is under
                        // the vehicle, which is its set-down spot when it is
                        // low over one.)
                        self.judge_set_down(cid, v.set_down, "put away");
                        self.report.set_down += 1;
                    }
                    changed.push(who);
                }
            }
        }
        // Vehicles gone in this half were put away by their owners, who then
        // wait like anyone who changed seat.
        for (vid, v) in was_v {
            if !self.vehicles.contains_key(vid) {
                assert!(
                    used_deed[idx(v.owner)],
                    "vehicle {vid} went with no deed used, {}",
                    self.what()
                );
                self.report.put_away += 1;
                changed.push(idx(v.owner));
            }
        }
        for who in changed {
            self.changed_at[who] = Some(self.tick);
        }
    }

    /// The rules of the step's half of a tick, and of where everything is
    /// when it is over.
    fn judge_step(
        &mut self,
        mid_v: &HashMap<EntityId, VehicleWas>,
        mid_c: &HashMap<ClientId, ClientWas>,
        tick_start_hp: &HashMap<ClientId, f32>,
    ) {
        let terrain = &self.terrain;
        let dt = TICK_DT.as_secs_f32();
        let mut changed: Vec<usize> = Vec::new();

        // Who left a seat in the step: only by their vehicle's ending.
        for cid in WHO {
            let (Some(mid), Some(conn)) = (mid_c.get(&cid), self.connections.get(&cid)) else {
                continue;
            };
            let now_aboard = conn.aboard.map(|a| (a.vehicle, a.seat));
            match (mid.aboard, now_aboard) {
                (a, b) if a == b => {}
                (Some((vid, _)), None) => {
                    assert!(
                        !self.vehicles.contains_key(&vid),
                        "player {cid} left a seat of a vehicle that is still there, {}",
                        self.what()
                    );
                    let Some(v) = mid_v.get(&vid) else {
                        panic!("player {cid} was aboard nothing, {}", self.what());
                    };
                    self.judge_set_down(cid, v.set_down, "the vehicle ended");
                    self.report.set_down += 1;
                    // Only an owner whose deed went while they rode pays, and
                    // only what the height costs (nothing over water deep
                    // enough to catch a fall).
                    let deed_went = cid == v.owner && !conn.inventory.holds(v.deed);
                    let height = (v.pose.pos.y - floor_under(terrain, v.kind, v.pose)).max(0.0);
                    let (mx, mz) = (v.pose.pos.x, v.pose.pos.z);
                    let cushioned = terrain
                        .water_level(mx, mz)
                        .is_some_and(|level| level - terrain.ground(mx, mz) >= CUSHION);
                    let cost = if deed_went && !cushioned {
                        landing_cost(height)
                    } else {
                        0.0
                    };
                    let want = (mid.hp - cost).max(0.0);
                    assert!(
                        (conn.hp - want).abs() <= 1e-3,
                        "player {cid} has {} hit points after a vehicle ended {height:.2} m up, \
                         not {want} (deed gone: {deed_went}), {}",
                        conn.hp,
                        self.what()
                    );
                    if cost > 0.0 {
                        self.report.fell += 1;
                    }
                    changed.push(idx(cid));
                }
                _ => panic!(
                    "player {cid} changed seat in the vehicle step, {}",
                    self.what()
                ),
            }
        }

        // Vehicles that ended in the step: their owner gone, their deed
        // gone, or empty for their park time.
        for (vid, v) in mid_v {
            if self.vehicles.contains_key(vid) {
                continue;
            }
            match self.connections.get(&v.owner) {
                None => self.report.owner_gone += 1,
                Some(owner) if !owner.inventory.holds(v.deed) => self.report.deed_lost += 1,
                Some(_) => {
                    assert!(
                        !mid_c
                            .values()
                            .any(|c| c.aboard.is_some_and(|a| a.0 == *vid)),
                        "vehicle {vid} went from under someone for no reason, {}",
                        self.what()
                    );
                    let since = self.empty_at.get(vid).copied().unwrap_or(self.tick);
                    assert!(
                        Self::secs(self.tick - since) + dt + 1e-4 >= v.kind.park_secs as f32,
                        "vehicle {vid} went after {} s empty; it waits {} s, {}",
                        Self::secs(self.tick - since),
                        v.kind.park_secs,
                        self.what()
                    );
                    self.report.idle += 1;
                }
            }
        }

        // Every vehicle that is there.
        let mut owners: Vec<ClientId> = Vec::new();
        for (vid, vehicle) in &self.vehicles {
            let kind = vehicle.kind;
            let pose = vehicle.pose;
            assert!(
                rules::air_pose_ok(terrain, kind, pose),
                "vehicle {vid} is where no vehicle may be ({}), {}",
                why_no_pose(terrain, kind, pose),
                self.what()
            );
            let floor = floor_under(terrain, kind, pose);
            assert!(
                pose.pos.y + EPS >= floor,
                "vehicle {vid} is under its floor ({floor}), {}",
                self.what()
            );
            assert!(
                pose.pos.y <= FLY_CEILING + EPS,
                "vehicle {vid} is over the zone's ceiling, {}",
                self.what()
            );
            assert!(
                is_landing(terrain, vehicle.set_down),
                "vehicle {vid}'s set-down spot {:?} is no place to set a body down, {}",
                vehicle.set_down,
                self.what()
            );
            let under = terrain.ground_vec(pose.pos);
            assert!(
                !is_landing(terrain, under)
                    || ((vehicle.set_down.x - under.x).abs() <= EPS
                        && (vehicle.set_down.z - under.z).abs() <= EPS),
                "vehicle {vid} is over a spot a body may be set down on, and its set-down \
                 spot is {:?}, {}",
                vehicle.set_down,
                self.what()
            );
            assert!(
                !owners.contains(&vehicle.owner),
                "player {} has two vehicles out, {}",
                vehicle.owner,
                self.what()
            );
            owners.push(vehicle.owner);
            let owner = self.connections.get(&vehicle.owner);
            assert!(
                owner.is_some_and(|o| o.inventory.holds(vehicle.deed)),
                "vehicle {vid} outlived its owner or its deed, {}",
                self.what()
            );
            // Seats hold whom they say.
            for (n, seat) in vehicle.seats.iter().enumerate() {
                if let Some(cid) = seat {
                    assert!(
                        self.connections
                            .get(cid)
                            .is_some_and(|c| c.aboard.map(|a| (a.vehicle, a.seat as usize))
                                == Some((*vid, n))),
                        "seat {n} of vehicle {vid} holds player {cid}, who is not in it, {}",
                        self.what()
                    );
                }
            }
            let occupied = self
                .connections
                .values()
                .any(|c| c.aboard.is_some_and(|a| a.vehicle == *vid));
            if occupied {
                self.empty_at.remove(vid);
            } else {
                let since = *self.empty_at.entry(*vid).or_insert(self.tick);
                assert!(
                    Self::secs(self.tick - since) <= kind.park_secs as f32 + 2.0 * dt,
                    "vehicle {vid} has stood empty {} s; it waits {} s, {}",
                    Self::secs(self.tick - since),
                    kind.park_secs,
                    self.what()
                );
            }
            if pose.pos.y - floor > VEHICLE_LAND_HEIGHT {
                self.report.high += 1;
            }
            if terrain.water_level(pose.pos.x, pose.pos.z).is_some() {
                self.report.over_water += 1;
            }

            // How it moved, from where the step found it.
            let Some(from) = mid_v.get(vid).map(|v| v.pose) else {
                continue;
            };
            let moved = (pose.pos.x - from.pos.x).abs() > 1e-6
                || (pose.pos.z - from.pos.z).abs() > 1e-6
                || (pose.pos.y - from.pos.y).abs() > 1e-6
                || (pose.yaw - from.yaw).abs() > 1e-6;
            let driver = mid_c
                .iter()
                .find(|(_, c)| c.aboard == Some((*vid, HELM)))
                .map(|(cid, c)| (*cid, *c));
            let reach = kind.speed * dt;
            match driver {
                None => assert!(
                    !moved,
                    "vehicle {vid} moved with nobody at its helm, from {from:?}, {}",
                    self.what()
                ),
                Some((_, d)) if !d.fresh => {
                    // Not steered: it holds, but for coming down under a
                    // ceiling the ground fell away from.
                    let sinking =
                        pose.pos.y < from.pos.y && from.pos.y > floor + VEHICLE_MAX_HEIGHT - EPS;
                    assert!(
                        (pose.pos.x - from.pos.x).abs() <= 1e-6
                            && (pose.pos.z - from.pos.z).abs() <= 1e-6
                            && (pose.yaw - from.yaw).abs() <= 1e-6
                            && ((pose.pos.y - from.pos.y).abs() <= EPS || sinking),
                        "vehicle {vid} moved with a driver the server has not heard from, \
                         from {from:?}, {}",
                        self.what()
                    );
                }
                Some((driver, _)) => {
                    let wanted = self
                        .connections
                        .get(&driver)
                        .map(|c| c.latest_direction)
                        .unwrap_or(Vec3f::ZERO);
                    if moved {
                        self.report.flown += 1;
                        if kind.id.starts_with("soak_") {
                            self.report.long_hulls += 1;
                        }
                        if mid_c
                            .values()
                            .any(|c| c.aboard.is_some_and(|a| a.0 == *vid && a.1 != HELM))
                        {
                            self.report.carried += 1;
                        }
                    }
                    let flat = ((pose.pos.x - from.pos.x).powi(2)
                        + (pose.pos.z - from.pos.z).powi(2))
                    .sqrt();
                    if wanted.length() > 0.01 && flat < wanted.length().min(1.0) * reach * 0.5 {
                        self.report.held += 1;
                    }
                }
            }
            let flat =
                ((pose.pos.x - from.pos.x).powi(2) + (pose.pos.z - from.pos.z).powi(2)).sqrt();
            assert!(
                flat <= reach + EPS,
                "vehicle {vid} went {flat:.3} m in a tick; its speed allows {reach:.3}, {}",
                self.what()
            );
            let turn = rules::wrap_angle(pose.yaw - from.yaw);
            assert!(
                turn.abs() <= kind.turn_rate * dt + EPS,
                "vehicle {vid} turned {turn:.3} rad in a tick, {}",
                self.what()
            );
            let rise = pose.pos.y - from.pos.y;
            assert!(
                rise <= reach + RISE + EPS && rise >= -reach - EPS,
                "vehicle {vid} rose {rise:.3} m in a tick; its speed allows {reach:.3}, {}",
                self.what()
            );
            // Its ceiling is a height over the floor under it: it is under
            // that, or was over it already (the ground fell away) and has
            // not climbed.
            assert!(
                pose.pos.y <= (floor + VEHICLE_MAX_HEIGHT).max(from.pos.y) + EPS,
                "vehicle {vid} climbed over its ceiling ({} over its floor), {}",
                pose.pos.y - floor,
                self.what()
            );
            // Nothing of the hull's inner half crossed a solid on the way:
            // along the move and the turn at the height it began at, then up
            // or down where it ended.
            if moved {
                let obstacles = terrain.obstacles();
                for k in 0..=16u8 {
                    let f = f32::from(k) / 16.0;
                    let at = Pose {
                        pos: Vec3f {
                            x: from.pos.x + (pose.pos.x - from.pos.x) * f,
                            y: from.pos.y,
                            z: from.pos.z + (pose.pos.z - from.pos.z) * f,
                        },
                        yaw: from.yaw + turn * f,
                    };
                    // (Between its two heights and no further: worked out
                    // from the rise, the last one can round a hair past the
                    // top the hull came down onto.)
                    let up = Pose {
                        pos: Vec3f {
                            y: (from.pos.y + rise * f)
                                .clamp(from.pos.y.min(pose.pos.y), from.pos.y.max(pose.pos.y)),
                            ..pose.pos
                        },
                        yaw: pose.yaw,
                    };
                    for way in [at, up] {
                        for c in &kind.hull {
                            let (x, z) = circle_at(way, c.x, c.z);
                            for span in kind.spans(way.pos.y) {
                                assert!(
                                    obstacles.is_free_at(P2::new(x, z), c.r * 0.5, span),
                                    "vehicle {vid}'s hull crossed a solid between {from:?} and \
                                     {pose:?} (at {way:?}), {}",
                                    self.what()
                                );
                            }
                        }
                    }
                }
            }
        }

        // Everyone aboard.
        for cid in WHO {
            let Some(conn) = self.connections.get(&cid) else {
                continue;
            };
            let Some(a) = conn.aboard else {
                continue;
            };
            let Some(vehicle) = self.vehicles.get(&a.vehicle) else {
                panic!(
                    "player {cid} is aboard a vehicle that is not there, {}",
                    self.what()
                );
            };
            assert!(
                vehicle.seats.get(a.seat as usize) == Some(&Some(cid)),
                "player {cid} is in a seat that does not hold them, {}",
                self.what()
            );
            let Some(seat) = vehicle.kind.seats.get(a.seat as usize) else {
                panic!("player {cid} is in a seat the kind has not got");
            };
            let (x, z) = circle_at(vehicle.pose, seat.x, seat.z);
            let y = vehicle.pose.pos.y + seat.y;
            assert!(
                (conn.pos.x - x).abs() <= 1e-3
                    && (conn.pos.y - y).abs() <= 1e-3
                    && (conn.pos.z - z).abs() <= 1e-3,
                "player {cid} is at {:?}, not in their seat at ({x}, {y}, {z}), {}",
                conn.pos,
                self.what()
            );
            assert!(
                !conn.vertical.airborne && !conn.swimming && !conn.is_sitting && !conn.is_flying(),
                "player {cid} falls, swims, sits or flies in a seat, {}",
                self.what()
            );
            assert!(conn.untouchable());
            let saved = conn.saved_pos();
            assert!(
                is_landing(terrain, saved)
                    && (saved.x - vehicle.set_down.x).abs() <= EPS
                    && (saved.z - vehicle.set_down.z).abs() <= EPS,
                "player {cid} aboard would be saved at {saved:?}, not the vehicle's set-down \
                 spot, {}",
                self.what()
            );
            let filed = conn.aoi_pos();
            assert!(
                (filed.x - vehicle.pose.pos.x).abs() <= 1e-3
                    && (filed.z - vehicle.pose.pos.z).abs() <= 1e-3,
                "player {cid} aboard is filed away from the vehicle"
            );
            if let Some(hp) = tick_start_hp.get(&cid) {
                assert!(
                    (conn.hp - hp).abs() <= 1e-4,
                    "player {cid} was hurt aboard a vehicle, {}",
                    self.what()
                );
            }
        }
        for who in changed {
            self.changed_at[who] = Some(self.tick);
        }
    }

    /// One tick: this tick's Moves, the requests, the vehicle step, the death
    /// sweep's set-down, the bodies on foot, the relay; each half judged.
    fn tick_once(&mut self) {
        let dt = TICK_DT.as_secs_f32();
        for (who, cid) in WHO.into_iter().enumerate() {
            let (direction, yaw) = match self.fly_mission(who) {
                Some(steer) => steer,
                None => {
                    let Some((direction, yaw, left)) = self.course[who] else {
                        continue;
                    };
                    self.course[who] = (left > 1).then_some((direction, yaw, left - 1));
                    (direction, yaw)
                }
            };
            self.sequence[who] += 1;
            let sequence = self.sequence[who];
            self.hear(
                cid,
                ClientWorldMsg::Move {
                    sequence,
                    direction,
                    jumping: false,
                    yaw,
                    crouching: false,
                },
            );
        }
        let now = self.now();
        let in_world = self.in_world();
        let was_v = self.snapshot_vehicles();
        let was_c = self.snapshot_clients();
        let tick_start_hp: HashMap<ClientId, f32> =
            was_c.iter().map(|(cid, c)| (*cid, c.hp)).collect();
        let requests = std::mem::take(&mut self.requests);
        let asked = requests
            .iter()
            .filter(|r| matches!(r, VehicleRequest::Board { .. }))
            .count() as u64;
        // Vehicles someone other than their owner asked for a seat aboard
        // this tick (the put-away rule of `judge_requests`).
        let boarded_by_others: HashSet<EntityId> = requests
            .iter()
            .filter_map(|r| match r {
                VehicleRequest::Board { cid, vehicle, .. }
                    if was_v.get(vehicle).is_some_and(|v| v.owner != *cid) =>
                {
                    Some(*vehicle)
                }
                _ => None,
            })
            .collect();
        let asked_off = std::mem::take(&mut self.asked_off);
        let used_deed = std::mem::take(&mut self.used_deed);
        let soak_summons = std::mem::take(&mut self.soak_summons);
        let mut soak_summoned = [false; N];
        let boards_before = self.report.boards + self.report.seat_moves;
        {
            let mut parts = VehicleParts {
                server: &mut self.server,
                connections: &mut self.connections,
                enemies: &mut self.enemies,
                vehicles: &mut self.vehicles,
                aoi: &self.aoi,
                terrain: &self.terrain,
            };
            apply_vehicle_requests(&mut parts, requests, now, &in_world);
            for (cid, kind) in soak_summons {
                // As a deed's use would be: only for a player who holds it.
                let holds = parts
                    .connections
                    .get(&cid)
                    .is_some_and(|c| c.inventory.holds(DEEDS[idx(cid)]));
                if let Some(item) = items::lookup(DEEDS[idx(cid)]).filter(|_| holds) {
                    summon_kind(&mut parts, cid, item, kind, now, &in_world);
                    soak_summoned[idx(cid)] = true;
                }
            }
        }
        self.judge_requests(
            &was_v,
            &was_c,
            asked_off,
            used_deed,
            soak_summoned,
            &boarded_by_others,
        );
        self.report.turned_away +=
            asked.saturating_sub(self.report.boards + self.report.seat_moves - boards_before);

        let mid_v = self.snapshot_vehicles();
        let mid_c = self.snapshot_clients();
        {
            let mut parts = VehicleParts {
                server: &mut self.server,
                connections: &mut self.connections,
                enemies: &mut self.enemies,
                vehicles: &mut self.vehicles,
                aoi: &self.aoi,
                terrain: &self.terrain,
            };
            step_vehicles(&mut parts, now, dt, &in_world);
        }
        if trace() {
            for id in self.vehicle_ids() {
                if let Some(v) = self.vehicles.get(&id) {
                    let steer = v
                        .helm()
                        .and_then(|cid| self.connections.get(&cid))
                        .map(|c| (c.latest_direction, c.yaw));
                    eprintln!(
                        "tick {} vehicle {id} ({}) {:?} steered {:?}",
                        self.tick, v.kind.id, v.pose, steer
                    );
                }
            }
        }
        self.judge_step(&mid_v, &mid_c, &tick_start_hp);

        // The death sweep's first act: whoever is dying aboard is set down
        // before the corpse is made. Then the death itself, as far as a
        // vehicle can tell: the body is dead and its bags are on the corpse.
        let mut dying: Vec<(ClientId, Option<Vec3f>)> = self
            .connections
            .iter()
            .filter(|(_, c)| c.hp <= 0.0 && !c.death_processed)
            .map(|(cid, c)| (*cid, c.aboard.map(|a| a.set_down)))
            .collect();
        dying.sort_unstable_by_key(|(cid, _)| *cid);
        if !dying.is_empty() {
            set_down_the_dying(&mut self.server, &mut self.connections, &self.terrain);
            for (cid, set_down) in dying {
                if let Some(spot) = set_down {
                    assert!(
                        self.connections
                            .get(&cid)
                            .is_some_and(|c| c.aboard.is_none()),
                        "player {cid} died in their seat, {}",
                        self.what()
                    );
                    self.judge_set_down(cid, spot, "died aboard");
                    self.report.died_aboard += 1;
                }
                if let Some(conn) = self.connections.get_mut(&cid) {
                    conn.death_processed = true;
                    conn.inventory.clear_all();
                }
            }
        }

        // The bodies on foot take their steps; everyone is filed where they are.
        for cid in &in_world {
            let Some(conn) = self.connections.get_mut(cid) else {
                continue;
            };
            let aboard = conn.aboard.is_some();
            let before = conn.pos;
            run_body_step(&mut self.server, *cid, conn, &self.terrain, now, dt);
            if aboard {
                let p = conn.pos;
                assert!(
                    p.x == before.x && p.y == before.y && p.z == before.z,
                    "the movement step moved a body aboard a vehicle"
                );
            }
            let p = conn.aoi_pos();
            let cell = aoi::cell_for(p.x, p.z);
            self.aoi.update(*cid as EntityId, conn.aoi_cell, cell);
            conn.aoi_cell = cell;
        }
        {
            let mut parts = VehicleParts {
                server: &mut self.server,
                connections: &mut self.connections,
                enemies: &mut self.enemies,
                vehicles: &mut self.vehicles,
                aoi: &self.aoi,
                terrain: &self.terrain,
            };
            relay_vehicles(&mut parts, now, &in_world);
        }
        self.report.ticks += 1;
        self.tick += 1;
    }

    // What the world does to a player between ticks.

    /// A port (a spell, a GM's summon): the server moves the body, which
    /// takes it off whatever it was aboard.
    /// A mission for a player at a helm: at the solid nearest their vehicle,
    /// its middle or a point that leaves it under some part of the hull.
    fn draw_mission(
        &self,
        u: &mut arbitrary::Unstructured,
        who: usize,
    ) -> arbitrary::Result<Option<Mission>> {
        let Some(vehicle) = self
            .connections
            .get(&WHO[who])
            .and_then(|c| c.aboard)
            .filter(|a| a.seat == HELM)
            .and_then(|a| self.vehicles.get(&a.vehicle))
        else {
            return Ok(None);
        };
        let pose = vehicle.pose;
        let Some(solid) = nearest_solid(&self.terrain, pose.pos.x, pose.pos.z) else {
            return Ok(None);
        };
        let widest = vehicle.kind.hull.iter().map(|c| c.r).fold(0.0, f32::max);
        let shift = [-1.0f32, -0.7, -0.5, 0.0, 0.0, 0.5, 0.7, 1.0];
        let x = solid.cx + *u.choose(&shift)? * (solid.half_x + widest);
        let z = solid.cz + *u.choose(&shift)? * (solid.half_z + widest);
        // Nose first, or any eighth of a turn off it (a long hull sideways).
        let heading = (-(x - pose.pos.x)).atan2(-(z - pose.pos.z));
        let yaw = rules::wrap_angle(
            heading + f32::from(u.int_in_range(0..=7u8)?) * std::f32::consts::TAU / 8.0,
        );
        let plan = if u.ratio(1u8, 2u8)? {
            Plan::Ram
        } else {
            Plan::Perch {
                over: solid.top + *u.choose(&[0.1f32, 0.5, 2.0])?,
            }
        };
        let ticks = *u.choose(&[40u32, 80, 160, 300])?;
        Ok(Some(Mission {
            plan,
            x,
            z,
            yaw,
            ticks,
        }))
    }

    /// What a player on a mission sends this tick: nothing (and the mission
    /// is over) unless they are at a helm with ticks left.
    fn fly_mission(&mut self, who: usize) -> Option<(Vec3, f32)> {
        let mission = self.mission[who]?;
        let steer = (|| {
            let a = self
                .connections
                .get(&WHO[who])?
                .aboard
                .filter(|a| a.seat == HELM)?;
            let vehicle = self.vehicles.get(&a.vehicle)?;
            let left = mission.ticks.checked_sub(1)?;
            let pose = vehicle.pose;
            let reach = vehicle.kind.speed * TICK_DT.as_secs_f32();
            let (dx, dz) = (mission.x - pose.pos.x, mission.z - pose.pos.z);
            let flat = (dx * dx + dz * dz).sqrt();
            let toward = |pace: f32| {
                if flat > 1e-4 {
                    Vec3 {
                        x: dx / flat * pace,
                        y: 0.0,
                        z: dz / flat * pace,
                    }
                } else {
                    Vec3 {
                        x: 0.0,
                        y: 0.0,
                        z: 0.0,
                    }
                }
            };
            let (direction, down) = match mission.plan {
                Plan::Ram => (toward(1.0), false),
                Plan::Perch { over } => {
                    if flat > 0.05 {
                        if pose.pos.y < over {
                            (
                                Vec3 {
                                    x: 0.0,
                                    y: 1.0,
                                    z: 0.0,
                                },
                                false,
                            )
                        } else {
                            (toward((flat / reach).min(1.0)), false)
                        }
                    } else {
                        (
                            Vec3 {
                                x: 0.0,
                                y: -1.0,
                                z: 0.0,
                            },
                            true,
                        )
                    }
                }
            };
            Some((direction, left, down))
        })();
        match steer {
            Some((direction, left, down)) => {
                self.mission[who] = Some(Mission {
                    ticks: left,
                    ..mission
                });
                if down {
                    self.report.perched += 1;
                } else if matches!(mission.plan, Plan::Ram) {
                    self.report.rammed += 1;
                }
                Some((direction, mission.yaw))
            }
            None => {
                self.mission[who] = None;
                None
            }
        }
    }

    /// A blow that lands between a message's arrival and the vehicle step: a
    /// tick applies its swings and casts before its vehicle requests, so
    /// whoever asked may be dying by the time they are answered.
    fn strike_down(&mut self, who: usize) {
        if let Some(conn) = self.connections.get_mut(&WHO[who]) {
            if conn.hp > 0.0 && !conn.death_processed {
                conn.hp = 0.0;
                self.report.struck += 1;
            }
        }
    }

    fn port(&mut self, who: usize, to: (f32, f32)) {
        let terrain = &self.terrain;
        let Some(conn) = self.connections.get_mut(&WHO[who]) else {
            return;
        };
        if conn.hp <= 0.0 || conn.death_processed {
            return;
        }
        let dest = terrain.obstacles().place(
            terrain,
            Vec3f {
                x: to.0,
                y: terrain.ground(to.0, to.1),
                z: to.1,
            },
        );
        if conn.aboard.is_some() {
            self.report.ported_off += 1;
        }
        conn.teleport_to(dest);
        assert!(conn.aboard.is_none(), "a port left a body in its seat");
    }

    fn hurt(&mut self, who: usize) {
        let now = self.now();
        let Some(conn) = self.connections.get_mut(&WHO[who]) else {
            return;
        };
        if conn.hp <= 0.0 || conn.death_processed {
            return;
        }
        conn.hp = (conn.hp - 1.0).max(1.0);
        conn.note_damage_taken(now);
        self.hurt_at[who] = Some(self.tick);
    }

    fn hunt(&mut self, who: usize, on: bool) {
        let id = WHO[who] as EntityId;
        if let Some(mob) = self.enemies.get_mut(&self.mob) {
            if on
                && self
                    .connections
                    .get(&WHO[who])
                    .is_some_and(|c| c.aboard.is_none())
            {
                mob.threat.insert(id, 10.0);
            } else {
                mob.threat.remove(&id);
            }
        }
    }

    fn toggle_deed(&mut self, who: usize) {
        let Some(conn) = self.connections.get_mut(&WHO[who]) else {
            return;
        };
        if conn.hp <= 0.0 || conn.death_processed {
            return;
        }
        if conn.inventory.holds(DEEDS[who]) {
            conn.inventory.clear_all();
        } else {
            give_deeds(conn, who);
        }
    }

    fn kill_or_respawn(&mut self, who: usize) {
        let terrain = &self.terrain;
        let Some(conn) = self.connections.get_mut(&WHO[who]) else {
            return;
        };
        if conn.death_processed {
            conn.hp = conn.max_hp;
            conn.death_processed = false;
            let dest = terrain.obstacles().place(terrain, Vec3f::ZERO);
            conn.teleport_to(dest);
            give_deeds(conn, who);
        } else if conn.hp > 0.0 {
            // The tick's sweep finds them.
            conn.hp = 0.0;
        }
    }

    fn quit_or_rejoin(&mut self, who: usize) {
        let cid = WHO[who];
        match self.connections.remove(&cid) {
            Some(conn) => {
                let saved = conn.saved_pos();
                if conn.aboard.is_some() {
                    assert!(
                        is_landing(&self.terrain, saved),
                        "player {cid} quit aboard and was saved at {saved:?}, {}",
                        self.what()
                    );
                    self.report.quit_aboard += 1;
                }
                self.aoi.remove(cid as EntityId, conn.aoi_cell);
                self.saved[who] = Some(saved);
                self.course[who] = None;
            }
            None => {
                let at = self.saved[who].unwrap_or(Vec3f::ZERO);
                self.join(cid, at);
                self.hurt_at[who] = None;
                self.changed_at[who] = None;
            }
        }
    }

    fn toggle_link(&mut self, who: usize) {
        let now = self.now();
        if let Some(conn) = self.connections.get_mut(&WHO[who]) {
            conn.linkdead_since = match conn.linkdead_since {
                Some(_) => None,
                None => Some(now),
            };
        }
    }
}

fn play(u: &mut arbitrary::Unstructured, v: &mut Voyage) -> arbitrary::Result<()> {
    while v.tick < MAX_VOYAGE_TICKS {
        let who = u.int_in_range(0..=N - 1)?;
        let cid = WHO[who];
        match u.int_in_range(0..=25u8)? {
            // Steer for a while: a helm's flies its vehicle, a walker's
            // walks, a passenger's does nothing.
            0..=5 => {
                let (direction, yaw) = draw_steer(u)?;
                v.course[who] = Some((direction, yaw, u.int_in_range(1..=60u32)?));
                v.mission[who] = None;
            }
            // A mission for a helm (above); a course for anyone else.
            6 | 7 => match v.draw_mission(u, who)? {
                Some(mission) => {
                    v.mission[who] = Some(mission);
                    v.course[who] = None;
                }
                None => {
                    let (direction, yaw) = draw_steer(u)?;
                    v.course[who] = Some((direction, yaw, u.int_in_range(1..=60u32)?));
                }
            },
            8 => {
                v.course[who] = None;
                v.mission[who] = None;
            }
            // The deed, used: a vehicle, or the vehicle put away.
            9..=11 => {
                let slot = SlotRef::BaseSlot {
                    idx: u8::from(u.ratio(1u8, 4u8)?),
                };
                v.hear(cid, ClientWorldMsg::UseConsumable { slot });
                if u.ratio(1u8, 30u8)? {
                    v.strike_down(who);
                }
            }
            // A seat asked for: on a vehicle that is there, or on nothing.
            // Half the time the player is brought to beside it first.
            12..=14 => {
                let ids = v.vehicle_ids();
                // Mostly one with a seat free, when there is one.
                let with_room: Vec<EntityId> = ids
                    .iter()
                    .copied()
                    .filter(|id| {
                        v.vehicles
                            .get(id)
                            .is_some_and(|veh| veh.seats.iter().any(Option::is_none))
                    })
                    .collect();
                let vehicle = if ids.is_empty() || u.ratio(1u8, 8u8)? {
                    *u.choose(&[VEHICLE_ID_BASE + 5, 0, 2, u64::MAX])?
                } else if !with_room.is_empty() && u.ratio(3u8, 4u8)? {
                    with_room[u.choose_index(with_room.len())?]
                } else {
                    ids[u.choose_index(ids.len())?]
                };
                let beside = v.vehicles.get(&vehicle).map(|veh| veh.pose.pos);
                let on_foot = v.connections.get(&cid).is_some_and(|c| c.aboard.is_none());
                if let Some(at) = beside.filter(|_| on_foot) {
                    match u.int_in_range(0..=3u8)? {
                        // Brought to beside it.
                        0 | 1 => {
                            let angle =
                                f32::from(u.int_in_range(0..=15u8)?) * std::f32::consts::TAU / 16.0;
                            let off = *u.choose(&[0.6f32, 1.2, 2.0, 3.5, 4.2])?;
                            v.port(who, (at.x + angle.cos() * off, at.z + angle.sin() * off));
                        }
                        // Brought to the far side of the solid nearest it.
                        2 => {
                            if let Some(solid) = nearest_solid(&v.terrain, at.x, at.z) {
                                let (dx, dz) = (solid.cx - at.x, solid.cz - at.z);
                                let len = (dx * dx + dz * dz).sqrt();
                                if len > 1e-3 {
                                    let (ux, uz) = (dx / len, dz / len);
                                    let past = solid.reach_along(ux, uz)
                                        + *u.choose(&[0.45f32, 0.8, 1.5])?;
                                    v.port(who, (solid.cx + ux * past, solid.cz + uz * past));
                                    v.report.across += 1;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let seat = *u.choose(&[ANY_SEAT, ANY_SEAT, ANY_SEAT, 0, 1, 2, 3, 7, 200])?;
                v.hear(cid, ClientWorldMsg::Board { vehicle, seat });
                if u.ratio(1u8, 30u8)? {
                    v.strike_down(who);
                }
            }
            // Brought to beside a vehicle (or anywhere) by a port.
            15 | 16 => {
                let ids = v.vehicle_ids();
                let to = if ids.is_empty() || u.ratio(1u8, 4u8)? {
                    draw_point(u, &v.terrain)?
                } else {
                    let id = ids[u.choose_index(ids.len())?];
                    let at = v.vehicles.get(&id).map_or(Vec3f::ZERO, |veh| veh.pose.pos);
                    let angle = f32::from(u.int_in_range(0..=15u8)?) * std::f32::consts::TAU / 16.0;
                    let off = *u.choose(&[0.0f32, 0.6, 1.2, 2.0, 3.5, 5.0, 9.0])?;
                    (at.x + angle.cos() * off, at.z + angle.sin() * off)
                };
                v.port(who, to);
            }
            17 | 18 => v.hear(cid, ClientWorldMsg::Disembark),
            // What a seat refuses.
            19 => {
                let other = WHO[(who + 1) % WHO.len()] as EntityId;
                let msg = match u.int_in_range(0..=9u8)? {
                    0 => ClientWorldMsg::Sit,
                    1 => ClientWorldMsg::DropItem {
                        location: "base".into(),
                        slot: 0,
                        count: 1,
                    },
                    2 => ClientWorldMsg::Attack {
                        target_id: other,
                        weapon_path: String::new(),
                        is_offhand: false,
                        dmg_type: protocol::world::DamageType::Physical,
                    },
                    3 => ClientWorldMsg::CastSpell {
                        spell_name: "Smite".into(),
                        target_id: Some(other),
                    },
                    4 => ClientWorldMsg::CastStartBroadcast {
                        spell_name: "Smite".into(),
                        duration: 1.0,
                    },
                    5 => ClientWorldMsg::UseSkill {
                        skill_name: "Kick".into(),
                        target_id: Some(v.mob),
                    },
                    6 => ClientWorldMsg::LootAll { bag_id: v.mob },
                    7 => ClientWorldMsg::BindAtCurrentLocation,
                    8 => ClientWorldMsg::DevFling {
                        height: draw_fling_height(u)?,
                    },
                    _ => ClientWorldMsg::LootToCursor { bag_id: v.mob },
                };
                v.hear(cid, msg);
            }
            20 => v.hurt(who),
            21 => {
                let on = u.ratio(1u8, 2u8)?;
                v.hunt(who, on);
            }
            22 => v.toggle_deed(who),
            23 => match u.int_in_range(0..=2u8)? {
                0 => v.kill_or_respawn(who),
                1 => v.quit_or_rejoin(who),
                _ => v.toggle_link(who),
            },
            // A GM's own way into the air (player 1 is one; the others are
            // not let).
            24 => {
                let line = if u.ratio(1u8, 3u8)? {
                    "fly off".to_string()
                } else {
                    draw_fly_line(u)?
                };
                v.hear(cid, ClientWorldMsg::GmCommand { line });
            }
            // A vehicle of one of the soak's own kinds, under them.
            _ => {
                let kinds = soak_kinds();
                if !kinds.is_empty() {
                    let kind = &kinds[u.choose_index(kinds.len())?];
                    v.soak_summons.push((cid, kind));
                }
            }
        }
        for _ in 0..u.int_in_range(1..=10u32)? {
            if v.tick >= MAX_VOYAGE_TICKS {
                return Ok(());
            }
            v.tick_once();
        }
    }
    Ok(())
}

/// One voyage from the fuzzer's bytes (above). Panics on a broken rule.
pub fn vehicle_voyage(data: &[u8]) -> VoyageReport {
    let mut input = arbitrary::Unstructured::new(data);
    let Ok(terrain) = draw_basin(&mut input) else {
        return VoyageReport::default();
    };
    let started = Instant::now();
    let mut server = renet::RenetServer::new(crate::world::connection_config());
    for cid in WHO {
        server.add_connection(cid);
    }
    let mob = Entity::from_spawn(
        0,
        terrain.ground_vec(Vec3f {
            x: 12.0,
            y: 0.0,
            z: 12.0,
        }),
        mobs::template(3.0, 10.0),
        started,
    );
    let mob_id = mob.id;
    let mut voyage = Voyage {
        server,
        connections: HashMap::new(),
        enemies: HashMap::from([(mob_id, mob)]),
        vehicles: HashMap::new(),
        aoi: AoiGrid::new(),
        terrain,
        started,
        tick: 0,
        mob: mob_id,
        sequence: [0; N],
        course: [None; N],
        mission: [None; N],
        requests: Vec::new(),
        asked_off: [false; N],
        used_deed: [false; N],
        soak_summons: Vec::new(),
        saved: [None; N],
        hurt_at: [None; N],
        changed_at: [None; N],
        empty_at: HashMap::new(),
        report: VoyageReport::default(),
    };
    // They stand a few metres apart on the town's flat ground.
    for (n, cid) in WHO.into_iter().enumerate() {
        voyage.join(
            cid,
            Vec3f {
                x: n as f32 * 2.5 - 3.75,
                y: 0.0,
                z: 0.0,
            },
        );
    }
    let _ = play(&mut input, &mut voyage);
    voyage.report
}

#[cfg(test)]
mod tests {
    use rand::{RngCore, SeedableRng};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The soak's own two kinds pass the table's load rules (a kind that did
    /// not would never be flown, and the soak would say nothing).
    #[test]
    fn the_soaks_own_kinds_load() {
        let kinds = super::soak_kinds();
        assert_eq!(
            kinds.len(),
            2,
            "{:?}",
            crate::world::vehicles::parse(super::SOAK_KINDS)
        );
    }

    /// Random voyages (above) through the real vehicle steps, the real
    /// handler and the real body step: in every tick of every one each
    /// vehicle is where a vehicle may be and went no further than its kind
    /// allows through nothing solid, seats and bodies agree, a seat was taken
    /// only by someone who might, and whoever left one is on the ground at a
    /// landing spot, unhurt unless they let their own deed go in the air.
    /// More on request, the first four hundred the same ones:
    /// `PD_SOAK_VOYAGES=20000 cargo test --release random_voyages`. A failure
    /// prints the voyage's bytes; `PD_SOAK_VOYAGE_HEX=<bytes>` plays that one
    /// alone.
    #[test]
    fn random_voyages_never_break_the_rules_of_a_vehicle() {
        if let Ok(asked) = std::env::var("PD_SOAK_VOYAGE_HEX") {
            let bytes: Vec<u8> = asked
                .as_bytes()
                .chunks(2)
                .filter_map(|pair| {
                    std::str::from_utf8(pair)
                        .ok()
                        .and_then(|h| u8::from_str_radix(h, 16).ok())
                })
                .collect();
            super::vehicle_voyage(&bytes);
            return;
        }
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x0050_445f_5645_4849);
        let mut buf: Vec<u8> = Vec::with_capacity(2048);
        let mut total = super::VoyageReport::default();
        let voyages = std::env::var("PD_SOAK_VOYAGES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(400, |asked| asked.max(400));
        for i in 0..voyages {
            buf.clear();
            buf.resize(400 + (rng.next_u32() as usize) % 1_200, 0);
            rng.fill_bytes(&mut buf);
            let r = match std::panic::catch_unwind(|| super::vehicle_voyage(&buf)) {
                Ok(r) => r,
                Err(why) => {
                    eprintln!("voyage {i} failed; PD_SOAK_VOYAGE_HEX={}", hex(&buf));
                    std::panic::resume_unwind(why);
                }
            };
            total.add(&r);
        }
        eprintln!("{total:?}");
        // The soak means nothing if nobody flew, nobody rode, nobody was
        // refused and nothing ended.
        let enough = total.ticks > 300_000
            && total.summons > 500
            && total.boards > 50
            && total.seat_moves > 5
            && total.disembarks > 60
            && total.put_away > 150
            && total.deed_lost > 150
            && total.owner_gone > 30
            && total.idle > 130
            && total.set_down > 200
            && total.fell > 20
            && total.flown > 15_000
            && total.held > 10_000
            && total.carried > 250
            && total.high > 25_000
            && total.long_hulls > 3_000
            && total.over_water > 1_500
            && total.ported_off > 200
            && total.died_aboard > 25
            && total.quit_aboard > 30
            && total.refused > 100
            && total.turned_away > 1_000
            && total.rammed > 2_000
            && total.perched > 400
            && total.across > 120
            && total.struck > 120;
        assert!(
            enough,
            "the voyages did not go where the rules bite: {total:?}"
        );
    }
}
