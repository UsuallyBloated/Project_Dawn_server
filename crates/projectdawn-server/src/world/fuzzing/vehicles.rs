//! The vehicle soak: random voyages through the real vehicle steps
//! (`tick/vehicles.rs`: `apply_vehicle_requests`, `step_vehicles`,
//! `relay_vehicles`), the real message handler and the real body step, held
//! to the rules of where a vehicle may be, who may be aboard one and where
//! anyone who leaves one is put (the client repo's docs/design/vehicles.md,
//! sections 3.4 to 3.8 and its exploit table).
//!
//! A voyage is built from bytes: a small basin round the town (this file's word
//! for the level dry ground in the middle, where the players begin and the zone's
//! edge is measured from; nothing is built there): fields, hills, crags with
//! cliffs, pits under a lake, a river down a channel into a pool, a lake north of
//! the town, the lakes with a second still water a step lower in part of them,
//! columns, crates, thin walls, decks and bridges, posts and thin walls standing
//! in the water; four players beside the town's middle, each with a deed (one a
//! two-seater's, one a rowboat's) and one a GM, and a mob that hunts whoever the
//! bytes say. Then the
//! players do what players and the world do, in any order: steer, use their
//! deed, ask for a seat (a real vehicle or a made-up one, any seat number),
//! ask to get off, send what a seat refuses, get hurt, die and come back,
//! lose their deed, quit and come back, drop their link, get ported to
//! beside a vehicle or to the water's edge, take to the air as a GM. Now
//! and then the soak puts a vehicle of a kind of its own under one of them:
//! a long tall hull that turns slowly, a thin one at the fastest a kind may
//! be, a wide deep boat, a boat as thin and as fast as a kind may be, and
//! two with a deck to walk on, one in the air and one on the water, which
//! the others are brought beside and come aboard. On a deck they walk, run
//! and jump about it, sit down on it, take a seat and get up again, while
//! whoever has the helm flies or rows it; and any Move may be made for a
//! place its sender is not in.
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
//!   the way; with a driver the server has not heard from it did not move,
//!   and with nobody at the helm it did not move but to come to rest: an air
//!   vehicle nobody flies, low over its floor, is on it wherever its hull
//!   may be there;
//! * a boat lies afloat by the soak's own reading: water a swimmer reaches
//!   under its middle and every point its hull is read at, at least its
//!   draft deep and no steeper than a boat rides, no step in the water under
//!   it, its base its draft under the surface, nothing solid in it; it went
//!   no further than its speed and the river's current allow, and with a
//!   driver the server has not heard from only as far as the current carries
//!   it; no stretch of its way longer than one piece of its step lay off
//!   water it floats on, and its middle crossed no wall of water; it
//!   appears only on such water within its owner's reach along a
//!   clear run; a swimmer takes a seat aboard a boat and nothing else; and
//!   whoever leaves one is in the water where it lay (afloat where it is
//!   deep, on the bed where it is waded), unhurt;
//! * the places aboard and the bodies in them agree: everyone aboard is in
//!   exactly one seat or on the deck of a vehicle that exists and holds them
//!   there, no more of them than its kind carries, is where that seat is or
//!   where their place on the deck is, neither falls through the world nor
//!   swims, is hurt by nothing, and would be saved on a spot a body may be
//!   set down on;
//! * on a deck a body is wholly inside its outline, on or over its floor, in
//!   nothing that stands on it, its head under the kind's top; it went no
//!   further than a run however the vehicle moved, rose no more than a step
//!   or a jump, jumped only when it stood on something and was asked to, and
//!   stood still when the server had not heard from it;
//! * a Move made for a place its sender is not in moves nothing, turns
//!   nobody and asks for no jump;
//! * a seat is taken only by the living, on the ground, out of a fight and
//!   past the wait, within the kind's reach of the hull along a clear run,
//!   on a vehicle not moving faster than a run; a deck is come aboard by the
//!   nearest gangway (its owner goes straight to its helm, when nobody has
//!   it), and its seats are taken from beside them; a vehicle appears only
//!   under its owner, on a spot a body could be set down on, with its owner
//!   at the helm;
//! * nobody leaves a seat without a cause, and whoever leaves is on the
//!   ground at a spot the soak's own reading calls a landing spot (dry, bare,
//!   landable, room for a body): under the vehicle, or at the foot of the
//!   nearest gangway that leads anywhere, when they got off (and then it was
//!   low), at the vehicle's set-down spot when it ended; unhurt,
//!   but for an owner whose deed went while they rode, who pays what the
//!   height costs and nothing else;
//! * a vehicle is its owner's deed: one a player, gone with its owner, its
//!   deed, or its park time empty; put away by an owner aboard it only
//!   when low, unless someone else has the helm;
//! * from aboard, a swing, a cast, a skill, a drop, a loot and a bind come to
//!   nothing, and from a seat a sit; a passenger's Moves steer nothing, and
//!   the handler seats and moves nobody.
//!
//! `cargo +nightly fuzz run vehicle_voyage` is the coverage-guided run.

use super::*;
use crate::world::aoi::{self, AoiGrid};
use crate::world::connection::{Aboard, Place};
use crate::world::decks::{Deck, OnDeck, SEAT_REACH};
use crate::world::entity::Entity;
use crate::world::obstacles::STEP_UP;
use crate::world::tick::{
    apply_vehicle_requests, relay_vehicles, set_down_the_dying, step_vehicles, summon_kind,
    VehicleParts, VehicleRequest,
};
use crate::world::vehicles::{self as rules, Medium, Pose, Vehicle, VehicleKind, HELM};
use crate::world::water::{FLOAT_DRAFT, WATER_REACH};
use crate::world::{
    VEHICLE_CHANGE_COOLDOWN, VEHICLE_COMBAT_LOCKOUT, VEHICLE_LAND_HEIGHT, VEHICLE_MAX_HEIGHT,
    VEHICLE_PLACE_COOLDOWN,
};
use protocol::world::{EntityId, MoveFrame, SlotRef, ANY_SEAT, ON_DECK, VEHICLE_ID_BASE};
use renet::ClientId;
use std::collections::HashSet;
use std::sync::OnceLock;

/// How long a voyage runs: 45 seconds, room for a fight's lockout to pass, a
/// vehicle to be flown across the basin and back, and a parked one to go.
const MAX_VOYAGE_TICKS: u32 = 900;
/// How many players a voyage has.
const N: usize = 4;
/// The players, and the deed each may hold: one of them a two-seater's, and
/// the last a rowboat's.
const WHO: [ClientId; N] = [1, 2, 3, 4];
const DEEDS: [&str; N] = [
    "res://data/loot/items/griffon_feather.tres",
    "res://data/loot/items/gyrocopter_key.tres",
    "res://data/loot/items/clockwork_ornithopter_key.tres",
    "res://data/loot/items/rowboat_oar.tres",
];
/// Which player holds the boat's deed.
const BOATMAN: usize = 3;
/// The first player holds a second deed as well, in the next slot: one
/// vehicle a player, however many deeds they carry. It is the two-seater's,
/// which waits where it is left: stepped down from, it is a vehicle of
/// theirs standing empty while they hold another deed.
const SECOND_DEED: &str = "res://data/loot/items/gyrocopter_key.tres";
/// Rounding, metres.
const EPS: f32 = 1e-3;
/// The furthest a body in the air on a deck comes down in a tick, m: under
/// 0.6 after the longest fall there is aboard (a jump, 1.2 m, off the highest
/// thing stood on, `fall::SAFE_DROP` over the floor).
const DECK_FALL_TICK: f32 = 0.7;
/// How high a jump rises over where it began, m (7 m/s against 20 m/s2).
const JUMP_RISE: f32 = 1.225;
/// How much higher than a tick's reach a step may lift a hull (the vehicle
/// rule's own slack for ground read on a slope), metres.
const RISE: f32 = 0.05;

/// Six kinds no deed names, for the soak alone: a long, tall hull that
/// turns slowly and carries four, a hull as thin as a body at the fastest a
/// kind may be (four sweep pieces a tick: what a thin wall would be crossed
/// by, if anything were), a boat with circles off its centre line and a
/// keel that grounds where a rowboat floats, a boat as thin and as fast
/// as the dart (what a post in the water, a spit of land or a step in the
/// water would be crossed by, were only the end of a boat's step asked
/// about), and the same small deck twice, on an air hull that holds three
/// and on a boat that holds four: a bench to step onto with a seat on it, a
/// crate a jump gets onto, a mast, a beam a head goes under and a jump does
/// not, the helm at its stern and a gangway to each side.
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

[[vehicle]]
id = "soak_scow"
name = "Soak Scow"
medium = "water"
speed = 5.0
turn_rate = 1.5
top = 3.2
draft = 0.9
boarding_reach = 4.0
park_secs = 5
hull = [[-1.1, 0.0, 1.2], [1.1, 0.0, 1.2], [0.0, 1.8, 1.2]]
seats = [[-1.1, 1.0, 0.0], [1.1, 1.0, 0.0], [0.0, 1.0, 1.8]]

[[vehicle]]
id = "soak_skiff"
name = "Soak Skiff"
medium = "water"
speed = 40.0
turn_rate = 20.0
top = 2.3
draft = 0.3
boarding_reach = 4.0
park_secs = 5
hull = [[0.0, 0.0, 0.4]]
seats = [[0.0, 0.3, 0.0]]

[[vehicle]]
id = "soak_ferry"
name = "Soak Ferry"
medium = "air"
speed = 12.0
turn_rate = 1.5
top = 5.6
boarding_reach = 4.0
park_secs = 5
hull = [[0.0, -2.0, 2.2], [0.0, 0.0, 2.2], [0.0, 2.0, 2.2]]
seats = [[0.0, 0.8, 2.6], [-1.1, 1.25, 0.9]]
[vehicle.deck]
floor = 0.8
capacity = 3
outline = [[1.5, 3.2], [-1.5, 3.2], [-1.5, -2.6], [-0.9, -3.2], [0.9, -3.2], [1.5, -2.6]]
gangways = [[1.1, 1.0, 2.9, 1.0], [-1.1, -1.0, -2.9, -1.0]]
boxes = [
  [-1.5, 0.2, -0.7, 1.6, 0.8, 1.25],
  [0.3, -2.6, 1.3, -1.6, 0.8, 1.9],
  [0.2, 1.8, 1.5, 2.1, 2.95, 3.2],
]
posts = [[0.0, -0.4, 0.15, 0.8, 5.5]]

[[vehicle]]
id = "soak_raft"
name = "Soak Raft"
medium = "water"
speed = 6.0
turn_rate = 1.0
top = 5.6
draft = 0.4
boarding_reach = 4.0
park_secs = 5
hull = [[0.0, -2.0, 2.2], [0.0, 0.0, 2.2], [0.0, 2.0, 2.2]]
seats = [[0.0, 0.8, 2.6], [-1.1, 1.25, 0.9]]
[vehicle.deck]
floor = 0.8
capacity = 4
outline = [[1.5, 3.2], [-1.5, 3.2], [-1.5, -2.6], [-0.9, -3.2], [0.9, -3.2], [1.5, -2.6]]
gangways = [[1.1, 1.0, 2.9, 1.0], [-1.1, -1.0, -2.9, -1.0]]
boxes = [
  [-1.5, 0.2, -0.7, 1.6, 0.8, 1.25],
  [0.3, -2.6, 1.3, -1.6, 0.8, 1.9],
  [0.2, 1.8, 1.5, 2.1, 2.95, 3.2],
]
posts = [[0.0, -0.4, 0.15, 0.8, 5.5]]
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
    /// Ticks an air vehicle nobody flew came to rest on the floor under it,
    /// and ticks one hung low over a floor its hull may not be on.
    pub came_to_rest: u64,
    pub hung_low: u64,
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
    /// Ticks an air helm pushed level from a lower water's surface at a
    /// wall of water too tall for it to climb in a tick (where the lower
    /// water meets a higher one).
    pub skimmed: u64,
    /// Seats asked for from the far side of a solid.
    pub across: u64,
    /// Askers struck down between their message and the step.
    pub struck: u64,
    /// Boats that appeared on the water beside their owners.
    pub launches: u64,
    /// Ticks a boat moved under a driver's hand, ticks one asked to move was
    /// held or turned aside, and ticks one was carried by the current alone
    /// (its driver not heard from).
    pub rowed: u64,
    pub boat_held: u64,
    pub drifted: u64,
    /// Ticks a boat lay where a river runs.
    pub on_a_river: u64,
    /// Seats taken from the water.
    pub swam_aboard: u64,
    /// Bodies that left a boat into the water: by getting off, and by its
    /// ending.
    pub into_the_water: u64,
    /// Ticks a boat's step was longer than one piece of it (tested more than
    /// once on the way).
    pub long_rows: u64,
    /// Ticks a boat moved beside a step in still water (the level a hull's
    /// length off its middle was another).
    pub by_a_step: u64,
    /// Ticks a boat moved with something standing in the water within two
    /// lengths of it.
    pub by_a_pile: u64,
    /// Bodies that came aboard onto a deck, got up out of a seat onto one,
    /// and took a seat from one; and those that left by a gangway.
    pub came_aboard: u64,
    pub got_up: u64,
    pub sat_down: u64,
    pub by_gangway: u64,
    /// Ticks a body walked on a deck, ticks one did while the vehicle moved
    /// under it, ticks one was held or turned aside there, ticks one stood on
    /// something that stands on the deck, and jumps taken on one.
    pub walked: u64,
    pub walked_under_way: u64,
    pub deck_held: u64,
    pub on_a_top: u64,
    pub deck_jumps: u64,
    /// Ticks a body on a deck was put out of the side of something it came
    /// down beside (further sideways than it asked to go).
    pub put_aside: u64,
    /// Ticks a deck carried as many as it may, and ticks someone sat on one.
    pub full_decks: u64,
    pub sat_on_deck: u64,
    /// Moves made aboard for a place their sender was not in.
    pub misframed: u64,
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
        self.came_to_rest += o.came_to_rest;
        self.hung_low += o.hung_low;
        self.long_hulls += o.long_hulls;
        self.over_water += o.over_water;
        self.ported_off += o.ported_off;
        self.died_aboard += o.died_aboard;
        self.quit_aboard += o.quit_aboard;
        self.refused += o.refused;
        self.turned_away += o.turned_away;
        self.rammed += o.rammed;
        self.perched += o.perched;
        self.skimmed += o.skimmed;
        self.across += o.across;
        self.struck += o.struck;
        self.launches += o.launches;
        self.rowed += o.rowed;
        self.boat_held += o.boat_held;
        self.drifted += o.drifted;
        self.on_a_river += o.on_a_river;
        self.swam_aboard += o.swam_aboard;
        self.into_the_water += o.into_the_water;
        self.long_rows += o.long_rows;
        self.by_a_step += o.by_a_step;
        self.by_a_pile += o.by_a_pile;
        self.came_aboard += o.came_aboard;
        self.got_up += o.got_up;
        self.sat_down += o.sat_down;
        self.by_gangway += o.by_gangway;
        self.walked += o.walked;
        self.walked_under_way += o.walked_under_way;
        self.deck_held += o.deck_held;
        self.on_a_top += o.on_a_top;
        self.deck_jumps += o.deck_jumps;
        self.put_aside += o.put_aside;
        self.full_decks += o.full_decks;
        self.sat_on_deck += o.sat_on_deck;
        self.misframed += o.misframed;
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
/// from there), flat round its middle, shaped one of seven ways further out,
/// with solids on it and, where it has pits, a lake over them; the sixth is
/// a river country (`river_country`) and the seventh a lake country
/// (`lake_country`).
fn draw_basin(u: &mut arbitrary::Unstructured) -> arbitrary::Result<Terrain> {
    let half = u.int_in_range(4..=7usize)?;
    let grid = half * 2;
    let cell = *u.choose(&[5.0f32, 10.0])?;
    // (Two chances in eight of a river country and one of a lake country:
    // the waters a boat is launched on within a walk of the town.)
    let style = match u.int_in_range(0..=7u8)? {
        6 => 5,
        7 => 6,
        s => s,
    };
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
                    // A river country: a channel across the basin north of
                    // the town, two rows of bed with a bank either side.
                    5 => {
                        if iz == half + 2 || iz == half + 3 {
                            RIVER_BED
                        } else {
                            0.0
                        }
                    }
                    // A lake country: the ground north of the town dug out
                    // from side to side, a bank all round it.
                    6 => {
                        if iz >= half + 2 && iz < grid && ix >= 1 && ix < grid {
                            LAKE_BED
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
    if style == 5 {
        return river_country(u, terrain, half, cell);
    }
    if style == 6 {
        return lake_country(u, terrain, half, cell);
    }
    if !u.ratio(1u8, 2u8)? {
        return Ok(terrain);
    }
    // A lake over every bit of ground lower than a little under the town's.
    let extent = grid as f32 * cell;
    let level = *u.choose(&[-0.5f32, -1.0, -2.5])?;
    let mut list = Vec::with_capacity(2);
    // Three lakes in four have a tarn in them: a second still water,
    // written first (so it decides the water where both reach), lower by a
    // step a hull rides over or by one no hull may lie across, its reach
    // ending inside the basin: a wall of water where it does.
    if u.ratio(3u8, 4u8)? {
        let (x, z) = draw_point(u, &terrain)?;
        list.push(Water {
            name: "the soak's tarn".into(),
            center: [x, z],
            level: level - *u.choose(&[0.15f32, 0.4, 0.6, 1.2])?,
            radius: *u.choose(&[6.0f32, 10.0, 16.0, 25.0])?,
        });
    }
    list.push(Water {
        name: "the soak's lake".into(),
        center: [0.0, 0.0],
        level,
        radius: extent * 4.0 + 100.0,
    });
    let waters = Waters::new(list).map_err(|_| arbitrary::Error::IncorrectFormat)?;
    let terrain = with_piles(u, terrain.with_waters(Arc::new(waters)))?;
    let dry = tops_out_of_the_water(&terrain);
    Ok(terrain.with_obstacles(Arc::new(dry)))
}

/// The same ground with up to three thin things standing in water deep
/// enough to float a boat: posts and thin walls from under the bed to well
/// over any hull. What a fast boat's step would carry it across, were only
/// its end asked about.
fn with_piles(u: &mut arbitrary::Unstructured, terrain: Terrain) -> arbitrary::Result<Terrain> {
    let count = *u.choose(&[0usize, 1, 2, 3])?;
    if count == 0 {
        return Ok(terrain);
    }
    // The water at least half a metre deep, 2.5 m apart.
    let (min_x, min_z) = terrain.min_corner();
    let extent = terrain.grid_size() as f32 * terrain.cell_size();
    let steps = (extent / 2.5) as usize;
    let mut deep = Vec::new();
    for iz in 0..=steps {
        for ix in 0..=steps {
            let (x, z) = (min_x + ix as f32 * 2.5, min_z + iz as f32 * 2.5);
            if terrain
                .water_level(x, z)
                .is_some_and(|level| level - terrain.ground(x, z) >= 0.5)
            {
                deep.push((x, z));
            }
        }
    }
    if deep.is_empty() {
        return Ok(terrain);
    }
    let obstacles = terrain.obstacles();
    let mut prisms: Vec<Prism> = (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .collect();
    for _ in 0..count {
        let (x, z) = deep[u.choose_index(deep.len())?];
        let Some(level) = terrain.water_level(x, z) else {
            continue;
        };
        // (A wall a tenth of a metre through: thinner than the gap two
        // pieces of a fast hull's step would leave, were they any longer.)
        let (half_x, half_z) = match u.int_in_range(0..=2u8)? {
            0 => (0.15, 0.15),
            1 => (0.05, 2.0),
            _ => (2.0, 0.05),
        };
        let (low, _) = ground_under(&terrain, x - half_x, z - half_z, x + half_x, z + half_z);
        let (base, top) = (low - 1.0, level + 5.0);
        prisms.push(if half_x == half_z {
            Prism::round(x, z, half_x, 6, base, top)
        } else {
            Prism::rect(x - half_x, z - half_z, x + half_x, z + half_z, base, top)
        });
    }
    Ok(match Obstacles::from_prisms(&prisms) {
        Ok(obstacles) => terrain.with_obstacles(Arc::new(obstacles)),
        Err(_) => terrain,
    })
}

/// How deep the lake country's lake is dug, m.
const LAKE_BED: f32 = -4.0;

/// The lake country's water: a lake over the dug ground north of the town
/// and, three times in four, a tarn written first (so it decides the water
/// where both reach) whose reach ends part of the way across the lake, a
/// step lower: a wall of water across it, small enough for a hull to ride
/// over or one no hull may lie across.
fn lake_country(
    u: &mut arbitrary::Unstructured,
    terrain: Terrain,
    half: usize,
    cell: f32,
) -> arbitrary::Result<Terrain> {
    let reach = half as f32 * cell;
    let level = *u.choose(&[-0.5f32, -1.0])?;
    let mut list = Vec::with_capacity(2);
    if u.ratio(3u8, 4u8)? {
        list.push(Water {
            name: "the soak's tarn".into(),
            center: [
                reach * *u.choose(&[-0.6f32, 0.0, 0.6, 1.0])?,
                reach * *u.choose(&[0.4f32, 0.7, 1.0])?,
            ],
            level: level - *u.choose(&[0.15f32, 0.4, 0.6, 1.2])?,
            radius: *u.choose(&[5.0f32, 8.0, 12.0, 20.0])?,
        });
    }
    list.push(Water {
        name: "the soak's lake".into(),
        center: [0.0, 0.0],
        level,
        radius: reach * 8.0 + 100.0,
    });
    let waters = Waters::new(list).map_err(|_| arbitrary::Error::IncorrectFormat)?;
    let terrain = with_piles(u, terrain.with_waters(Arc::new(waters)))?;
    let dry = tops_out_of_the_water(&terrain);
    Ok(terrain.with_obstacles(Arc::new(dry)))
}

/// How deep the river country's channel is dug, m.
const RIVER_BED: f32 = -3.5;

/// The river country's water: a river down the channel from its west end
/// into a pool at its east end, its surface under the banks all the way (so
/// the town stays dry). Half of them run gently from end to end; the others
/// have a rapid north of the town that no boat lies on, with a level reach
/// above it and below it.
fn river_country(
    u: &mut arbitrary::Unstructured,
    terrain: Terrain,
    half: usize,
    cell: f32,
) -> arbitrary::Result<Terrain> {
    let reach = half as f32 * cell;
    let z = 2.5 * cell;
    let rapid = u.ratio(1u8, 2u8)?;
    let speed = *u.choose(&[0.0f32, 0.5, 1.0, 1.3])?;
    let (west, pool) = if rapid {
        (-0.3f32, -1.6f32)
    } else {
        (-0.5, -0.9)
    };
    let point = |x: f32, level: f32| RiverPoint {
        at: [x, z],
        level,
        speed,
    };
    let mut points = vec![point(-reach + cell, west)];
    if rapid {
        points.push(point(-4.0, west - 0.05));
        points.push(point(4.0, pool + 0.05));
    }
    points.push(point(reach - 2.0 * cell, pool));
    let water = Water {
        name: "the soak's pool".into(),
        center: [reach - 2.0 * cell, z],
        level: pool,
        radius: 2.0 * cell,
    };
    let river = River {
        name: "the soak's river".into(),
        width: *u.choose(&[20.0f32, 24.0])?,
        points,
    };
    let waters = Waters::new(vec![water])
        .and_then(|w| w.with_rivers(vec![river]))
        .map_err(|_| arbitrary::Error::IncorrectFormat)?;
    let terrain = with_piles(u, terrain.with_waters(Arc::new(waters)))?;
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
    /// Ticks it waits for its helm: a mission drawn with its vehicle (a
    /// soak summon) begins in a tick or two, when the vehicle is there.
    waiting: u32,
}

#[derive(Clone, Copy)]
enum Plan {
    /// Level and flat out at the point: into whatever stands there.
    Ram,
    /// Up to `over`, across to over the point, then down onto it.
    Perch { over: f32 },
    /// Up to `over`, across to over `low` (on a lower water, a hull's
    /// length back from a wall of water too tall for the hull to climb in a
    /// tick), straight down onto the water there (an air vehicle over water
    /// comes to rest on its surface, at `level`), then level and flat out at
    /// the point past the wall: into it.
    Skim {
        low: (f32, f32),
        level: f32,
        over: f32,
    },
}

/// A wall of water: a wet point on a lower water (`level`) with a higher
/// still water `STEP_LOOK` off along `(dx, dz)`, and `low`, a point a hull's
/// length back from it on the same lower water.
#[derive(Clone, Copy)]
struct Wall {
    x: f32,
    z: f32,
    level: f32,
    dx: f32,
    dz: f32,
    low: (f32, f32),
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

/// How far a point of a deck's plane is from a convex outline, by the soak's
/// own reading: to the nearest point of its edge, negative inside.
fn outline_gap(corners: &[P2], x: f32, z: f32) -> f32 {
    let (mut near, mut inside) = (f32::INFINITY, true);
    for (k, a) in corners.iter().enumerate() {
        let b = corners[(k + 1) % corners.len()];
        let (ex, ez) = (b.x - a.x, b.z - a.z);
        let (px, pz) = (x - a.x, z - a.z);
        inside &= ex * pz - ez * px >= 0.0;
        let along = ((px * ex + pz * ez) / (ex * ex + ez * ez)).clamp(0.0, 1.0);
        near = near.min((px - ex * along).hypot(pz - ez * along));
    }
    if inside {
        -near
    } else {
        near
    }
}

/// What is wrong with where a body is on a deck, by the soak's own reading of
/// the design; `None` when nothing is: its circle inside the outline, its
/// feet on or over the floor, its head under the kind's top, and none of it
/// in anything that stands there (what it may stand on stops it only from
/// more than a step below its top on foot, or from under its top in the air,
/// where what was a step up from the floor it jumped off is still none;
/// anything else stops it at every height its head reaches); and on its feet
/// it stands on something (the deck's floor, or the top of a thing that is
/// stood on and that some part of it is over), and is not down in a top its
/// middle is over.
fn wrong_on_deck(kind: &VehicleKind, deck: &Deck, body: &OnDeck) -> Option<String> {
    let (x, y, z) = (body.pos.x, body.pos.y, body.pos.z);
    let edge = -outline_gap(&deck.outline, x, z);
    if !(edge >= BODY_RADIUS - 3e-3) {
        return Some(format!("{edge:.4} m inside the outline"));
    }
    if !(y >= deck.floor - EPS) {
        return Some(format!("under the floor ({})", deck.floor));
    }
    if !(y + BODY_HEIGHT <= kind.top + EPS) {
        return Some(format!("its head over the kind's top ({})", kind.top));
    }
    let v = body.vertical;
    let lift = if !v.airborne {
        STEP_UP
    } else if y >= v.from_y {
        (v.from_y + STEP_UP - y).max(0.0)
    } else {
        0.0
    };
    for p in deck.standing() {
        let floor = p.flags & FLAG_STAND != 0;
        let meets = y + BODY_HEIGHT > p.base + EPS && (!floor || y < p.top - lift - EPS);
        let gap = outline_gap(&p.corners, x, z);
        if meets && !(gap >= BODY_RADIUS - 3e-3) {
            return Some(format!(
                "{gap:.4} m off something from {} to {} that stands there",
                p.base, p.top
            ));
        }
    }
    if !v.airborne {
        let stood_on = || deck.standing().filter(|p| p.flags & FLAG_STAND != 0);
        let on_floor = (y - deck.floor).abs() <= 2e-3;
        let on_a_top = stood_on()
            .any(|p| (y - p.top).abs() <= 2e-3 && outline_gap(&p.corners, x, z) < BODY_RADIUS);
        if !on_floor && !on_a_top {
            return Some("on its feet with nothing under them".into());
        }
        let sunk = stood_on().find(|p| {
            outline_gap(&p.corners, x, z) <= -1e-3 && p.top <= y + STEP_UP && y < p.top - 2e-3
        });
        if let Some(p) = sunk {
            return Some(format!("down in a top at {} its middle is over", p.top));
        }
    }
    None
}

/// Whether a body may be set down at `p`, by the soak's own reading of the
/// design: on the ground, dry, bare (no standable top over the ground under
/// any part of the body: under a roof's edge is not bare, and a crack between
/// two roofs that a point fits through is no way down for a body), room for
/// a body, and ground a foot reaches from the town.
fn is_landing(terrain: &Terrain, p: Vec3f) -> bool {
    let ground = terrain.ground(p.x, p.z);
    (p.y - ground).abs() <= EPS
        && terrain.water_level(p.x, p.z).is_none()
        && terrain
            .obstacles()
            .top_under(P2::new(p.x, p.z), BODY_RADIUS, f32::MAX)
            .is_none_or(|top| top <= ground)
        && terrain
            .obstacles()
            .is_free_at(P2::new(p.x, p.z), BODY_RADIUS, Span::on_foot(ground))
        && terrain.flight_map().landable(p.x, p.z)
}

/// Where a body leaving a boat over (x, z) is put, by the soak's own reading
/// of the design: in the water there, at the floating height where it is
/// deep enough to swim and on the bed where it is waded; nowhere where there
/// is no water, no room for a body, or water no swimmer reaches from the
/// town.
fn water_spot_at(terrain: &Terrain, x: f32, z: f32) -> Option<Vec3f> {
    let ground = terrain.ground(x, z);
    let float = terrain.water_level(x, z)? - FLOAT_DRAFT;
    let y = if ground < float { float } else { ground };
    (terrain
        .obstacles()
        .is_free_at(P2::new(x, z), BODY_RADIUS, Span::in_air(y))
        && terrain.flight_map().landable(x, z))
    .then_some(Vec3f { x, y, z })
}

/// Whether still water at another level lies `off` metres from (x, z) along
/// either axis: a step in the water (a river's fall is not one; where a
/// river runs, its grade says so).
fn water_step_near(terrain: &Terrain, x: f32, z: f32, off: f32) -> bool {
    let Some(here) = still_level(terrain, x, z) else {
        return false;
    };
    WALL_LOOKS.iter().any(|(dx, dz)| {
        still_level(terrain, x + dx * off, z + dz * off)
            .is_some_and(|there| (there - here).abs() > 0.1)
    })
}

/// The level of still water at (x, z) (no river's fall), or `None`.
fn still_level(terrain: &Terrain, x: f32, z: f32) -> Option<f32> {
    terrain
        .water_level(x, z)
        .filter(|_| terrain.water_grade(x, z) == 0.0)
}

/// The four ways a step in the water is looked for, and how far.
const WALL_LOOKS: [(f32, f32); 4] = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)];
const STEP_LOOK: f32 = 2.5;

/// Whether `p` is such a spot.
fn is_water_spot(terrain: &Terrain, p: Vec3f) -> bool {
    water_spot_at(terrain, p.x, p.z).is_some_and(|spot| (p.y - spot.y).abs() <= EPS)
}

/// Whether a body leaving a vehicle of this medium may be put at `p`: on
/// the ground from the air, in the water from a boat, and never the other
/// way about.
fn fits(terrain: &Terrain, medium: Medium, p: Vec3f) -> bool {
    match medium {
        Medium::Air => is_landing(terrain, p),
        Medium::Water => is_water_spot(terrain, p),
    }
}

/// Where everyone aboard an air vehicle that is low at `pose` gets off, but
/// by a gangway, by the soak's own reading of the design: under its middle, or
/// under the part of its hull nearest the middle, wherever first a body may be
/// put on the ground no further under the hull than a vehicle lands from.
fn low_spot(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> Option<Vec3f> {
    let mut parts: Vec<(f32, f32)> = kind.hull.iter().map(|c| (c.x, c.z)).collect();
    parts.sort_by(|a, b| a.0.hypot(a.1).total_cmp(&b.0.hypot(b.1)));
    parts.insert(0, (0.0, 0.0));
    parts.into_iter().find_map(|(px, pz)| {
        let (x, z) = circle_at(pose, px, pz);
        let at = Vec3f {
            x,
            y: terrain.ground(x, z),
            z,
        };
        (is_landing(terrain, at) && pose.pos.y - at.y <= VEHICLE_LAND_HEIGHT + EPS).then_some(at)
    })
}

/// Where everyone aboard a vehicle is put when it ends where it is, or when
/// anything else but themselves takes them off it there, and whether it had
/// landed, by the soak's own reading of the design: an air vehicle that is
/// low has, and they get off it; from any other they are put at its set-down
/// spot.
fn left_at(terrain: &Terrain, kind: &VehicleKind, pose: Pose, set_down: Vec3f) -> (Vec3f, bool) {
    let low = match kind.medium {
        Medium::Air => low_spot(terrain, kind, pose),
        Medium::Water => None,
    };
    (low.unwrap_or(set_down), low.is_some())
}

fn ends_at(terrain: &Terrain, v: &VehicleWas) -> (Vec3f, bool) {
    left_at(terrain, v.kind, v.pose, v.set_down)
}

/// The level of the water at (x, z) when a boat of this kind floats on it,
/// by the soak's own reading of the design: water a swimmer reaches from
/// the town, at least the kind's draft deep and no steeper than a boat
/// rides.
fn floats_on(terrain: &Terrain, kind: &VehicleKind, x: f32, z: f32) -> Option<f32> {
    let level = terrain.water_level(x, z)?;
    (level - terrain.ground(x, z) >= kind.draft
        && terrain.water_grade(x, z) <= rules::BOAT_MAX_GRADE
        && terrain.flight_map().landable(x, z))
    .then_some(level)
}

/// Whether a boat may lie at `pose`, by the soak's own reading of the
/// design: under its middle and every point its hull is read at there is
/// water a swimmer reaches from the town, at least its draft deep and no
/// steeper than a boat rides; no part of the hull lies across a step in the
/// water; its base is its draft under the surface at its middle; and nothing
/// solid is in it from its base to its top.
fn is_afloat(terrain: &Terrain, kind: &VehicleKind, pose: Pose) -> bool {
    let read = |x: f32, z: f32| floats_on(terrain, kind, x, z);
    let Some(middle) = read(pose.pos.x, pose.pos.z) else {
        return false;
    };
    if (pose.pos.y - (middle - kind.draft)).abs() > EPS {
        return false;
    }
    for c in &kind.hull {
        let (x, z) = circle_at(pose, c.x, c.z);
        for (sx, sz) in [
            (x, z),
            (x + c.r, z),
            (x - c.r, z),
            (x, z + c.r),
            (x, z - c.r),
        ] {
            let Some(level) = read(sx, sz) else {
                return false;
            };
            let far = ((sx - pose.pos.x).powi(2) + (sz - pose.pos.z).powi(2)).sqrt();
            let step = rules::WATER_LEVEL_TOLERANCE + rules::BOAT_MAX_GRADE * far;
            if (level - middle).abs() > step + EPS {
                return false;
            }
        }
        for span in kind.spans(pose.pos.y) {
            if !terrain.obstacles().is_free_at(P2::new(x, z), c.r, span) {
                return false;
            }
        }
    }
    true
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

/// What a player sends along with their course: whether they jump on the
/// way, and whether their Moves are made for a place they are not in.
#[derive(Clone, Copy, Default)]
struct Habit {
    jumps: bool,
    misframed: bool,
}

/// A player as they were at some point of a tick.
#[derive(Clone, Copy)]
struct ClientWas {
    /// The vehicle and seat (`ON_DECK` on its deck).
    aboard: Option<(EntityId, u8)>,
    /// Where on a deck, for one who is on one.
    deck: Option<OnDeck>,
    /// What their last Move asked of a deck: a pace (1 a full run), a jump.
    pace: f32,
    wants_jump: bool,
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
    habit: [Habit; N],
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
    /// The basin's water a swimmer reaches, as points 2.5 m apart: where a
    /// port to the water goes.
    wet: Vec<(f32, f32)>,
    /// Those of them beside a step in the water (still water at another
    /// level 2.5 m off), each with its own level; and those with something
    /// standing in the water or over it within five metres. A port to the
    /// water goes to one of the first a third of the time and to one of the
    /// second a sixth (left to chance, a boat seldom meets either), and a
    /// boat's helm is now and then sent across the nearest step.
    steps: Vec<(f32, f32, f32)>,
    by_piles: Vec<(f32, f32)>,
    /// Where the solids that stand in the water or over it have their
    /// middles.
    piles: Vec<(f32, f32)>,
    /// The tarn, where the basin has one: its middle and how far it
    /// reaches. Its wall of water is a circle, so it faces every way.
    tarn: Option<(f32, f32, f32)>,
    /// The soak's own books: when it last hurt each player, when each last
    /// changed seat in a way the wait counts, and since when each vehicle
    /// has stood empty.
    hurt_at: [Option<u32>; N],
    changed_at: [Option<u32>; N],
    /// The height each body in the air on a deck left its footing at.
    left_at: [Option<f32>; N],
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
                    "\n  vehicle {id} ({}) of {} at {:?}, seats {:?}, on deck {:?}, set-down {:?}",
                    v.kind.id, v.owner, v.pose, v.seats, v.walkers, v.set_down
                );
            }
        }
        for cid in WHO {
            if let Some(c) = self.connections.get(&cid) {
                out += &format!(
                    "\n  player {cid} at {:?}, hp {}, aboard {:?}",
                    c.pos,
                    c.hp,
                    c.aboard.map(|a| (a.vehicle, a.place))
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
        let aboard = conn.aboard.map(|a| (a.vehicle, a.told_as()));
        let sat = conn.is_sitting;
        // A Move made for a place this body is not in, and what must not
        // change for it.
        let facings = |c: &PerConnection| {
            let on_deck = c.aboard.as_ref().and_then(Aboard::on_deck);
            (c.yaw, on_deck.map(|d| d.yaw), c.jump_wanted)
        };
        let misframed = match &msg {
            ClientWorldMsg::Move {
                frame,
                direction: d,
                yaw,
                ..
            } => {
                // (The dead's Moves, and ones with a number that is none, are
                // dropped before anything is read of them.)
                let read =
                    !conn.death_processed && [d.x, d.y, d.z, *yaw].iter().all(|v| v.is_finite());
                (read && *frame != conn.move_frame()).then(|| facings(conn))
            }
            _ => None,
        };
        let sits = matches!(msg, ClientWorldMsg::Sit);
        let no_place_for_it = matches!(
            msg,
            ClientWorldMsg::DropItem { .. }
                | ClientWorldMsg::LootItem { .. }
                | ClientWorldMsg::LootAll { .. }
                | ClientWorldMsg::LootToCursor { .. }
                | ClientWorldMsg::BindAtCurrentLocation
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
            conn.aboard.map(|a| (a.vehicle, a.told_as())),
            aboard,
            "a message changed player {cid}'s seat"
        );
        if let Some(before) = misframed {
            let d = conn.latest_direction;
            assert!(
                d.x == 0.0 && d.y == 0.0 && d.z == 0.0 && facings(conn) == before,
                "a Move made for another place asked player {cid} for {d:?} and a facing"
            );
            if aboard.is_some() {
                self.report.misframed += 1;
            }
        }
        if let Some((_, seat)) = aboard {
            assert!(!conn.is_flying(), "player {cid} took off from a seat");
            assert!(
                seat == ON_DECK || !conn.is_sitting,
                "player {cid} sat down in a seat"
            );
            assert!(
                !(sits && seat == ON_DECK) || conn.is_sitting,
                "player {cid} could not sit down on a deck"
            );
            let d = conn.latest_direction;
            if seat == HELM {
                assert!(
                    d.length() <= 1.0 + 1e-5,
                    "a helm's direction of {d:?} was stored"
                );
            } else if seat == ON_DECK {
                assert!(
                    d.length() <= 1.0 + 1e-5 && d.y == 0.0,
                    "a walker's direction of {d:?} was stored"
                );
            } else {
                assert!(
                    d.x == 0.0 && d.y == 0.0 && d.z == 0.0,
                    "a passenger's direction of {d:?} was stored"
                );
            }
            if no_place_for_it || (sits && seat != ON_DECK) {
                assert_eq!(conn.is_sitting, sat);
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
                apply_fling(&mut self.server, cid, conn, terrain, height);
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
                        aboard: c.aboard.map(|a| (a.vehicle, a.told_as())),
                        deck: c.aboard.as_ref().and_then(Aboard::on_deck).copied(),
                        pace: c.latest_direction.length(),
                        wants_jump: c.jump_wanted,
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
        self.waited_for(who, VEHICLE_CHANGE_COOLDOWN)
    }

    fn waited_for(&self, who: usize, wait: std::time::Duration) -> bool {
        self.changed_at[who].is_none_or(|t| Self::secs(self.tick - t) + 1e-4 >= wait.as_secs_f32())
    }

    /// Out of a fight, by the soak's book: not hurt inside the lockout.
    fn out_of_a_fight(&self, who: usize) -> bool {
        self.hurt_at[who].is_none_or(|t| {
            Self::secs(self.tick - t) + 1e-4 >= VEHICLE_COMBAT_LOCKOUT.as_secs_f32()
        })
    }

    /// A body that left a vehicle: at `at`, which is a landing spot on the
    /// ground for one that left the air and a spot in the water for one that
    /// left a boat.
    fn judge_set_down(&self, cid: ClientId, at: Vec3f, why: &str, medium: Medium) {
        let Some(conn) = self.connections.get(&cid) else {
            return;
        };
        let p = conn.pos;
        assert!(
            fits(&self.terrain, medium, p),
            "player {cid} was put at {p:?}, which is no place to set a body down from \
             {medium:?} ({why}), {}",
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
            let now_aboard = conn.aboard.map(|a| (a.vehicle, a.told_as()));
            match (was.aboard, now_aboard) {
                (None, None) => {}
                (Some(a), Some(b)) if a == b => {}
                (None, Some((vid, seat))) => {
                    // A seat taken from the ground, or a boat's from the water.
                    let from_water = self
                        .vehicles
                        .get(&vid)
                        .is_some_and(|v| v.kind.medium == Medium::Water);
                    assert!(
                        was.alive
                            && !was.flying
                            && !was.airborne
                            && !was.hunted
                            && (!was.swimming || from_water),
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
                            match vehicle.kind.medium {
                                Medium::Air => {
                                    let under = Vec3f {
                                        y: terrain.ground(was.pos.x, was.pos.z),
                                        ..was.pos
                                    };
                                    assert!(
                                        is_landing(terrain, under),
                                        "a vehicle appeared over {under:?}, where nobody may be \
                                         set down, {}",
                                        self.what()
                                    );
                                    assert!(
                                        (vehicle.pose.pos.x - was.pos.x).abs() <= EPS
                                            && (vehicle.pose.pos.z - was.pos.z).abs() <= EPS,
                                        "a vehicle appeared away from its owner, {}",
                                        self.what()
                                    );
                                }
                                Medium::Water => {
                                    // On the water, afloat, in its owner's
                                    // reach along a clear run: the owner is
                                    // seated at once, so a berth across a
                                    // wall would be a way through it.
                                    let (kind, pose) = (vehicle.kind, vehicle.pose);
                                    assert!(
                                        is_afloat(terrain, kind, pose),
                                        "a boat appeared at {pose:?}, where none floats, {}",
                                        self.what()
                                    );
                                    assert!(
                                        hull_gap(kind, pose, was.pos) <= kind.boarding_reach + EPS,
                                        "a boat appeared {:.2} m from its owner (the reach is \
                                         {}), {}",
                                        hull_gap(kind, pose, was.pos),
                                        kind.boarding_reach,
                                        self.what()
                                    );
                                    assert!(
                                        kind.hull.iter().any(|c| {
                                            let (x, z) = circle_at(pose, c.x, c.z);
                                            terrain.obstacles().run_clear_at(
                                                P2::of(was.pos),
                                                P2::new(x, z),
                                                BODY_RADIUS,
                                                Span::on_foot(was.pos.y),
                                            )
                                        }),
                                        "a boat appeared across a wall from its owner, {}",
                                        self.what()
                                    );
                                    self.report.launches += 1;
                                }
                            }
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
                            if was.swimming {
                                self.report.swam_aboard += 1;
                            }
                            if let Some(deck) = &v.kind.deck {
                                // Up the nearest gangway onto the deck, or, for
                                // its owner, to a free helm.
                                match conn.aboard.map(|a| a.place) {
                                    Some(Place::Deck(body)) => {
                                        let far = |g: P2| {
                                            let (x, z) = circle_at(vehicle.pose, g.x, g.z);
                                            (x - was.pos.x).hypot(z - was.pos.z)
                                        };
                                        let nearest = deck
                                            .gangways
                                            .iter()
                                            .map(|g| far(g.ground))
                                            .fold(f32::INFINITY, f32::min);
                                        assert!(
                                            deck.gangways.iter().any(|g| {
                                                (body.pos.x - g.deck.x).abs() <= EPS
                                                    && (body.pos.z - g.deck.z).abs() <= EPS
                                                    && far(g.ground) <= nearest + EPS
                                            }) && body.pos.y == deck.floor
                                                && !body.vertical.airborne,
                                            "player {cid} came aboard at {:?}, by no gangway \
                                             nearest them, {}",
                                            body.pos,
                                            self.what()
                                        );
                                        self.report.came_aboard += 1;
                                    }
                                    _ => assert!(
                                        seat == HELM && cid == vehicle.owner,
                                        "player {cid} took seat {seat} of a vehicle with a deck \
                                         from the ground, {}",
                                        self.what()
                                    ),
                                }
                            }
                        }
                    }
                    changed.push(who);
                }
                (Some((v0, s0)), Some((v1, s1))) => {
                    assert!(
                        v0 == v1,
                        "player {cid} went from one vehicle to another without the ground, {}",
                        self.what()
                    );
                    let kind = self.vehicles.get(&v1).map(|v| v.kind);
                    // (Shorter between two places on one deck.)
                    let wait = if kind.is_some_and(|k| k.deck.is_some()) {
                        VEHICLE_PLACE_COOLDOWN
                    } else {
                        VEHICLE_CHANGE_COOLDOWN
                    };
                    assert!(
                        self.waited_for(who, wait),
                        "player {cid} changed seat inside the wait, {}",
                        self.what()
                    );
                    self.report.seat_moves += 1;
                    changed.push(who);
                    if let Some(kind) = kind.filter(|k| k.deck.is_some()) {
                        // A seat is taken from beside it, and got up out of
                        // where it is.
                        let seat = |n: u8| kind.seats.get(n as usize).copied();
                        let stood = match was.deck {
                            Some(body) => Some((body.pos.x, body.pos.z)),
                            None => seat(s0).map(|s| (s.x, s.z)),
                        };
                        let (Some((x, z)), Some(aboard)) = (stood, conn.aboard) else {
                            panic!("player {cid} was in no place aboard, {}", self.what());
                        };
                        let (to, reach) = match aboard.place {
                            Place::Seat(n) => (seat(n).map(|s| (s.x, s.z)), SEAT_REACH),
                            Place::Deck(body) => (Some((body.pos.x, body.pos.z)), 0.0),
                        };
                        assert!(
                            to.is_some_and(|(tx, tz)| (tx - x).hypot(tz - z) <= reach + EPS),
                            "player {cid} went from ({x}, {z}) to {to:?} on a deck, {}",
                            self.what()
                        );
                        if s1 == ON_DECK {
                            self.report.got_up += 1;
                        } else if s0 == ON_DECK {
                            self.report.sat_down += 1;
                        }
                    }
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
                        if v.kind.medium == Medium::Air {
                            assert!(
                                height <= VEHICLE_LAND_HEIGHT + EPS,
                                "player {cid} got off {height:.2} m up, {}",
                                self.what()
                            );
                        }
                        // Down the nearest gangway (from where they were
                        // aboard) whose foot is a place for a body in reach
                        // of the hull, and no drop from it; under its middle
                        // where none is.
                        let stood = match (was.deck, was.aboard) {
                            (Some(body), _) => P2::of(body.pos),
                            (None, Some((_, n))) => v
                                .kind
                                .seats
                                .get(n as usize)
                                .map_or(P2::new(0.0, 0.0), |s| P2::new(s.x, s.z)),
                            _ => P2::new(0.0, 0.0),
                        };
                        let mut gangways = v
                            .kind
                            .deck
                            .as_ref()
                            .map(|d| d.gangways.clone())
                            .unwrap_or_default();
                        gangways.sort_by(|a, b| {
                            a.deck.dist_to(stood).total_cmp(&b.deck.dist_to(stood))
                        });
                        let foot = gangways.iter().find_map(|g| {
                            let (x, z) = circle_at(v.pose, g.ground.x, g.ground.z);
                            let at = match v.kind.medium {
                                Medium::Air => Vec3f {
                                    x,
                                    y: terrain.ground(x, z),
                                    z,
                                },
                                Medium::Water => water_spot_at(terrain, x, z)?,
                            };
                            let no_drop = v.kind.medium == Medium::Water
                                || v.pose.pos.y - at.y <= VEHICLE_LAND_HEIGHT + EPS;
                            (no_drop
                                && fits(terrain, v.kind.medium, at)
                                && rules::in_boarding_reach(terrain, v.kind, v.pose, at))
                            .then_some(at)
                        });
                        if foot.is_some() {
                            self.report.by_gangway += 1;
                        }
                        match v.kind.medium {
                            _ if foot.is_some() => {
                                let at = foot.unwrap_or(v.pose.pos);
                                self.judge_set_down(cid, at, "by a gangway", v.kind.medium);
                                if v.kind.medium == Medium::Water {
                                    self.report.into_the_water += 1;
                                }
                            }
                            Medium::Air => {
                                let at = low_spot(terrain, v.kind, v.pose).unwrap_or(v.pose.pos);
                                self.judge_set_down(cid, at, "got off", Medium::Air);
                            }
                            Medium::Water => {
                                // Into the water where the boat lies; where
                                // no body can be put there (a rock under the
                                // hull), at the boat's set-down spot.
                                let at = water_spot_at(terrain, v.pose.pos.x, v.pose.pos.z)
                                    .unwrap_or(v.set_down);
                                self.judge_set_down(cid, at, "climbed out", Medium::Water);
                                self.report.into_the_water += 1;
                            }
                        }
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
                        let landed = v.kind.medium == Medium::Air
                            && owner_aboard
                            && helm.is_none_or(|at_helm| at_helm == v.owner);
                        let sure = !boarded_by_others.contains(&vid);
                        if landed && sure {
                            assert!(
                                height <= VEHICLE_LAND_HEIGHT + EPS,
                                "a vehicle its owner could fly was put away {height:.2} m up, {}",
                                self.what()
                            );
                            if helm.is_none() {
                                self.report.put_away_helm_empty += 1;
                            }
                        }
                        let (at, _) = ends_at(terrain, v);
                        self.judge_set_down(cid, at, "put away", v.kind.medium);
                        self.report.set_down += 1;
                        if v.kind.medium == Medium::Water {
                            self.report.into_the_water += 1;
                        }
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
            let now_aboard = conn.aboard.map(|a| (a.vehicle, a.told_as()));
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
                    let (at, landed) = ends_at(terrain, v);
                    self.judge_set_down(cid, at, "the vehicle ended", v.kind.medium);
                    self.report.set_down += 1;
                    if v.kind.medium == Medium::Water {
                        self.report.into_the_water += 1;
                    }
                    // Only an owner whose deed went while they rode pays, and
                    // only what the height costs (nothing where it had landed,
                    // nor over water deep enough to catch a fall).
                    let deed_went = cid == v.owner && !conn.inventory.holds(v.deed);
                    // (Over the floor under its hull, or over where they are
                    // set down: whichever is more.)
                    let floor = floor_under(terrain, v.kind, v.pose).min(v.set_down.y);
                    let height = (v.pose.pos.y - floor).max(0.0);
                    let (mx, mz) = (v.pose.pos.x, v.pose.pos.z);
                    let cushioned = terrain
                        .water_level(mx, mz)
                        .is_some_and(|level| level - terrain.ground(mx, mz) >= CUSHION);
                    let cost = if deed_went && !landed && !cushioned {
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
            let floor = floor_under(terrain, kind, pose);
            match kind.medium {
                Medium::Air => {
                    assert!(
                        rules::air_pose_ok(terrain, kind, pose),
                        "vehicle {vid} is where no vehicle may be ({}), {}",
                        why_no_pose(terrain, kind, pose),
                        self.what()
                    );
                    assert!(
                        pose.pos.y + EPS >= floor,
                        "vehicle {vid} is under its floor ({floor}), {}",
                        self.what()
                    );
                }
                Medium::Water => {
                    let (x, z) = (pose.pos.x, pose.pos.z);
                    assert!(
                        is_afloat(terrain, kind, pose) && rules::water_pose_ok(terrain, kind, pose),
                        "boat {vid} is where no boat floats (under its middle: water at {:?} \
                         over ground at {}, falling {} in 1), {}",
                        terrain.water_level(x, z),
                        terrain.ground(x, z),
                        terrain.water_grade(x, z),
                        self.what()
                    );
                }
            }
            assert!(
                pose.pos.y <= FLY_CEILING + EPS,
                "vehicle {vid} is over the zone's ceiling, {}",
                self.what()
            );
            assert!(
                fits(terrain, kind.medium, vehicle.set_down),
                "vehicle {vid}'s set-down spot {:?} is no place to set a body down, {}",
                vehicle.set_down,
                self.what()
            );
            // Over a spot a body may be set down on (the ground under a
            // flier, the water under a boat's middle), that spot is its
            // set-down spot.
            let under = match kind.medium {
                Medium::Air => {
                    Some(terrain.ground_vec(pose.pos)).filter(|u| is_landing(terrain, *u))
                }
                Medium::Water => water_spot_at(terrain, pose.pos.x, pose.pos.z),
            };
            assert!(
                under.is_none_or(|u| (vehicle.set_down.x - u.x).abs() <= EPS
                    && (vehicle.set_down.z - u.z).abs() <= EPS),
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
                            .is_some_and(|c| c.aboard.map(|a| (a.vehicle, a.told_as() as usize))
                                == Some((*vid, n))),
                        "seat {n} of vehicle {vid} holds player {cid}, who is not in it, {}",
                        self.what()
                    );
                }
            }
            // And its deck; and it carries no more than its kind may.
            for (n, cid) in vehicle.walkers.iter().enumerate() {
                assert!(
                    kind.deck.is_some()
                        && !vehicle.walkers[..n].contains(cid)
                        && self
                            .connections
                            .get(cid)
                            .is_some_and(|c| c.aboard.map(|a| (a.vehicle, a.told_as()))
                                == Some((*vid, ON_DECK))),
                    "vehicle {vid} has player {cid} on its deck, who is not there, {}",
                    self.what()
                );
            }
            let carried = vehicle.occupants().count();
            assert!(
                carried <= kind.capacity(),
                "vehicle {vid} carries {carried} and may carry {}, {}",
                kind.capacity(),
                self.what()
            );
            if kind.deck.is_some() && carried == kind.capacity() {
                self.report.full_decks += 1;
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
            let boat = kind.medium == Medium::Water;
            if !boat && pose.pos.y - floor > VEHICLE_LAND_HEIGHT {
                self.report.high += 1;
            }
            // Nobody at the helm of an air vehicle low over its floor: it is
            // on it, or its hull may not be there. (Judged clear of both
            // thresholds: the server reads the floor its own way.)
            let over = pose.pos.y - floor;
            if !boat
                && vehicle.helm().is_none()
                && over > 2.0 * EPS
                && over <= VEHICLE_LAND_HEIGHT - EPS
            {
                let rest = Pose {
                    pos: Vec3f {
                        y: floor,
                        ..pose.pos
                    },
                    ..pose
                };
                assert!(
                    !rules::air_pose_ok(terrain, kind, rest),
                    "vehicle {vid} hangs {over:.2} m over its floor with nobody at its helm, \
                     where it could rest, {}",
                    self.what()
                );
                self.report.hung_low += 1;
            }
            if !boat && terrain.water_level(pose.pos.x, pose.pos.z).is_some() {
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
            // How far the river carries a boat in a tick, from where the
            // step found it; nothing in the air and on still water.
            let drift = if boat {
                let (cx, cz) = terrain.current(from.pos.x, from.pos.z);
                (cx * cx + cz * cz).sqrt() * dt
            } else {
                0.0
            };
            if boat && drift > 0.0 {
                self.report.on_a_river += 1;
            }
            let flat =
                ((pose.pos.x - from.pos.x).powi(2) + (pose.pos.z - from.pos.z).powi(2)).sqrt();
            // Nobody flies it: it lies or hangs where it was left, but for
            // an air vehicle low over its floor coming to rest on it,
            // straight down (which is no flight: its speed does not bound
            // it).
            let came_to_rest = driver.is_none()
                && !boat
                && (pose.pos.x - from.pos.x).abs() <= 1e-6
                && (pose.pos.z - from.pos.z).abs() <= 1e-6
                && (pose.yaw - from.yaw).abs() <= 1e-6
                && pose.pos.y < from.pos.y
                && from.pos.y - floor_under(terrain, kind, from) <= VEHICLE_LAND_HEIGHT + EPS
                && (pose.pos.y - floor).abs() <= EPS;
            match driver {
                None => {
                    assert!(
                        !moved || came_to_rest,
                        "vehicle {vid} moved with nobody at its helm, from {from:?}, {}",
                        self.what()
                    );
                    if came_to_rest {
                        self.report.came_to_rest += 1;
                    }
                }
                Some((_, d)) if !d.fresh && boat => {
                    // Not rowed: the current alone carries it, and it does
                    // not turn.
                    assert!(
                        flat <= drift + EPS && (pose.yaw - from.yaw).abs() <= 1e-6,
                        "boat {vid} went {flat:.3} m with a driver the server has not heard \
                         from (the current carries it {drift:.3}), from {from:?}, {}",
                        self.what()
                    );
                    if flat > 1e-6 {
                        self.report.drifted += 1;
                    }
                }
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
                        if boat {
                            self.report.rowed += 1;
                        }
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
                    // (A boat reads no climb or dive in what is asked.)
                    let asked = if boat {
                        (wanted.x * wanted.x + wanted.z * wanted.z).sqrt()
                    } else {
                        wanted.length()
                    };
                    if asked > 0.01 && flat < asked.min(1.0) * reach * 0.5 {
                        self.report.held += 1;
                        if boat {
                            self.report.boat_held += 1;
                        }
                    }
                }
            }
            assert!(
                flat <= reach + drift + EPS,
                "vehicle {vid} went {flat:.3} m in a tick; its speed allows {reach:.3} and the \
                 current {drift:.3}, {}",
                self.what()
            );
            let turn = rules::wrap_angle(pose.yaw - from.yaw);
            assert!(
                turn.abs() <= kind.turn_rate * dt + EPS,
                "vehicle {vid} turned {turn:.3} rad in a tick, {}",
                self.what()
            );
            let rise = pose.pos.y - from.pos.y;
            if boat {
                // A boat's height is the water's: it rides down a gentle
                // reach and over a small step, and never up or down a wall
                // of water (a hull that crosses a step has had part of
                // itself on each side of it). Each piece of its step may
                // ride a small step from the piece before it; how many
                // pieces, from how far the hull went and turned (one more
                // where that lies on the line between two counts).
                let length = kind
                    .hull
                    .iter()
                    .map(|c| (c.x * c.x + c.z * c.z).sqrt() + c.r)
                    .fold(0.0, f32::max);
                let thinnest = kind.hull.iter().map(|c| c.r).fold(f32::INFINITY, f32::min);
                let swept = flat + (length - thinnest).max(0.0) * turn.abs();
                let pieces = (swept / (rules::SWEEP_PIECE * thinnest) + 1e-3)
                    .ceil()
                    .clamp(1.0, rules::MAX_SWEEP_PIECES as f32);
                let most = pieces * rules::WATER_LEVEL_TOLERANCE
                    + rules::BOAT_MAX_GRADE * (flat + length)
                    + EPS;
                assert!(
                    rise.abs() <= most,
                    "boat {vid} rose {rise:.3} m in a tick; the water allows {most:.3}, {}",
                    self.what()
                );
            } else {
                assert!(
                    rise <= reach + RISE + EPS && (rise >= -reach - EPS || came_to_rest),
                    "vehicle {vid} rose {rise:.3} m in a tick; its speed allows {reach:.3}, {}",
                    self.what()
                );
                // Its ceiling is a height over the floor under it: it is
                // under that, or was over it already (the ground fell away)
                // and has not climbed.
                assert!(
                    pose.pos.y <= (floor + VEHICLE_MAX_HEIGHT).max(from.pos.y) + EPS,
                    "vehicle {vid} climbed over its ceiling ({} over its floor), {}",
                    pose.pos.y - floor,
                    self.what()
                );
            }
            if boat && moved {
                // No stretch of its way longer than one piece of its step
                // lay off water it floats on: a step is tested in pieces no
                // longer than `SWEEP_PIECE` of its smallest radius, and at
                // each the hull's middle is on such water. Read along the
                // straight line its middle took.
                let thinnest = kind.hull.iter().map(|c| c.r).fold(f32::INFINITY, f32::min);
                let piece = rules::SWEEP_PIECE * thinnest;
                let samples = 64u8;
                let spacing = flat / f32::from(samples);
                let (mut run, mut longest) = (0u32, 0u32);
                // Nor did its middle cross a wall of water: from one point
                // of the way on water it floats on to the next such point,
                // the surface is no further up or down than a hull rides
                // over.
                let mut last: Option<(f32, u8)> = None;
                for k in 0..=samples {
                    let f = f32::from(k) / f32::from(samples);
                    let x = from.pos.x + (pose.pos.x - from.pos.x) * f;
                    let z = from.pos.z + (pose.pos.z - from.pos.z) * f;
                    let Some(level) = floats_on(terrain, kind, x, z) else {
                        run += 1;
                        longest = longest.max(run);
                        continue;
                    };
                    run = 0;
                    if let Some((before, at)) = last {
                        let apart = spacing * f32::from(k - at);
                        let step = rules::WATER_LEVEL_TOLERANCE + rules::BOAT_MAX_GRADE * apart;
                        assert!(
                            (level - before).abs() <= step + EPS,
                            "boat {vid}'s middle crossed a step of {:.2} m in the water between \
                             {from:?} and {pose:?}, {}",
                            level - before,
                            self.what()
                        );
                    }
                    last = Some((level, k));
                }
                let crossed = longest.saturating_sub(1) as f32 * spacing;
                assert!(
                    crossed <= piece + EPS,
                    "boat {vid} went over {crossed:.2} m that floats no boat, between {from:?} \
                     and {pose:?}; its step is tested every {piece:.2} m, {}",
                    self.what()
                );
                if flat > piece {
                    self.report.long_rows += 1;
                }
                let length = kind
                    .hull
                    .iter()
                    .map(|c| (c.x * c.x + c.z * c.z).sqrt() + c.r)
                    .fold(0.0, f32::max);
                // (A hull's length off its middle, and a little: where the
                // rule about a step in the water begins to bite.)
                if water_step_near(terrain, pose.pos.x, pose.pos.z, length + 1.0) {
                    self.report.by_a_step += 1;
                }
                if self
                    .piles
                    .iter()
                    .any(|(px, pz)| (px - pose.pos.x).hypot(pz - pose.pos.z) <= 2.0 * length + 2.0)
                {
                    self.report.by_a_pile += 1;
                }
            }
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
            let local = match a.place {
                Place::Seat(n) => {
                    assert!(
                        vehicle.seats.get(n as usize) == Some(&Some(cid)),
                        "player {cid} is in a seat that does not hold them, {}",
                        self.what()
                    );
                    let Some(seat) = vehicle.kind.seats.get(n as usize) else {
                        panic!("player {cid} is in a seat the kind has not got");
                    };
                    assert!(
                        !conn.is_sitting,
                        "player {cid} sits on the floor in a seat, {}",
                        self.what()
                    );
                    (seat.x, seat.y, seat.z)
                }
                Place::Deck(body) => {
                    let Some(deck) = &vehicle.kind.deck else {
                        panic!("player {cid} is on a deck the kind has not got");
                    };
                    assert!(
                        vehicle.walkers.contains(&cid),
                        "player {cid} is on a deck that does not hold them, {}",
                        self.what()
                    );
                    if let Some(wrong) = wrong_on_deck(vehicle.kind, deck, &body) {
                        panic!(
                            "player {cid} is at {body:?} on a deck: {wrong}, {}",
                            self.what()
                        );
                    }
                    let facing = rules::wrap_angle(vehicle.pose.yaw + body.yaw - conn.yaw);
                    assert!(
                        facing.abs() <= 1e-3,
                        "player {cid} faces {} in the world and {} on a deck that heads {}, {}",
                        conn.yaw,
                        body.yaw,
                        vehicle.pose.yaw,
                        self.what()
                    );
                    if conn.is_sitting {
                        self.report.sat_on_deck += 1;
                    }
                    if !body.vertical.airborne && body.pos.y > deck.floor + EPS {
                        self.report.on_a_top += 1;
                    }
                    // How it went there, from where the step found it.
                    let was = mid_c
                        .get(&cid)
                        .filter(|c| c.aboard == Some((a.vehicle, ON_DECK)));
                    let who = idx(cid);
                    if was.and_then(|c| c.deck).is_none() {
                        self.left_at[who] = None;
                    }
                    if let Some((mid, from)) = was.and_then(|c| Some((c, c.deck?))) {
                        let flat = (body.pos.x - from.pos.x).hypot(body.pos.z - from.pos.z);
                        let rise = body.pos.y - from.pos.y;
                        let asked = if mid.fresh {
                            mid.pace * RUN_SPEED * dt
                        } else {
                            0.0
                        };
                        // Unasked, a body goes sideways only out of the side
                        // of a thing it was part-way onto and has come down
                        // beside, and no further than its own radius.
                        let reach = BODY_RADIUS + asked * PIECE_STRETCH;
                        let put_out = rise < -EPS
                            && deck.standing().any(|p| {
                                p.flags & FLAG_STAND != 0
                                    && p.top > from.pos.y + EPS
                                    && outline_gap(&p.corners, from.pos.x, from.pos.z) < reach
                            });
                        let aside = if put_out { BODY_RADIUS } else { 0.0 };
                        assert!(
                            flat <= asked * PIECE_STRETCH + aside + EPS,
                            "player {cid} went {flat:.3} m on a deck in a tick, asked for \
                             {asked:.3}, from {from:?} to {body:?}, {}",
                            self.what()
                        );
                        if flat > asked * PIECE_STRETCH + EPS {
                            self.report.put_aside += 1;
                        }
                        // The soak's own book of where a body in the air left
                        // its footing. In the air it goes up by its own speed,
                        // or is carried onto a top no more than a step over
                        // that footing and rises on from there: the ground's
                        // rule since the interiors, a jump up a step is taken
                        // as a jump (`fall::vertical_step`), and a deck is
                        // walked by the ground's rule. (Before, a top met on
                        // the way up was landed on, and this book said "never
                        // more than a jump over there": the long run of
                        // 2026-12-24, voyage 684, was that rule and not the
                        // deck.) What must never come back is the step going
                        // up with the body: carried onto a top a step over its
                        // feet at every height of a jump, it mounted what
                        // stood a jump and a step up (the review of
                        // 2026-12-22). The first of the two asks that.
                        if !from.vertical.airborne {
                            self.left_at[who] = body.vertical.airborne.then_some(from.pos.y);
                        }
                        if let Some(left) = self.left_at[who] {
                            let speed = if from.vertical.airborne {
                                from.vertical.vy
                            } else {
                                crate::world::fall::JUMP_SPEED
                            };
                            assert!(
                                rise <= speed.max(0.0) * dt + EPS
                                    || body.pos.y <= left + STEP_UP + EPS,
                                "player {cid} in the air was carried {rise:.3} m up in a tick, \
                                 to {:.3} m over where it left its footing: more than its own \
                                 speed ({speed}) takes it, and onto more than a step over \
                                 there, from {from:?} to {body:?}, {}",
                                body.pos.y - left,
                                self.what()
                            );
                            assert!(
                                body.pos.y <= left + STEP_UP + JUMP_RISE + 2e-3,
                                "player {cid} is {:.3} m over where it left its footing, more \
                                 than a step and a jump, at {body:?}, {}",
                                body.pos.y - left,
                                self.what()
                            );
                        }
                        if !body.vertical.airborne {
                            self.left_at[who] = None;
                        }
                        // Up, a step. Down: a fall's worst tick; or, for a
                        // body on its feet before and after, the floor
                        // followed down as far as the ground's own rule
                        // follows it and no further (the snap, and what a
                        // floor's steepest slope falls over the step taken:
                        // 0.86 m at a run, so a body run off a low top is
                        // set down beside it, and one walked off it falls).
                        let on_its_feet = !from.vertical.airborne && !body.vertical.airborne;
                        let down = if on_its_feet {
                            flat * crate::world::fall::floor_tan()
                                + crate::world::fall::FLOOR_SNAP_LENGTH
                        } else {
                            DECK_FALL_TICK
                        };
                        assert!(
                            (-down - EPS..=STEP_UP + EPS).contains(&rise),
                            "player {cid} went {rise:.3} m up on a deck in a tick ({flat:.3} m \
                             across), from {from:?} to {body:?}, {}",
                            self.what()
                        );
                        if body.vertical.airborne && !from.vertical.airborne && rise > 0.0 {
                            assert!(
                                mid.wants_jump,
                                "player {cid} jumped on a deck from {from:?}, unasked, {}",
                                self.what()
                            );
                            self.report.deck_jumps += 1;
                        }
                        if flat > 1e-4 {
                            self.report.walked += 1;
                            let under_way = mid_v.get(&a.vehicle).is_some_and(|v| {
                                v.pose.pos.distance_to(vehicle.pose.pos) > 1e-4
                                    || (v.pose.yaw - vehicle.pose.yaw).abs() > 1e-4
                            });
                            if under_way {
                                self.report.walked_under_way += 1;
                            }
                        }
                        if asked > 0.01 && flat < asked * 0.5 {
                            self.report.deck_held += 1;
                        }
                    }
                    (body.pos.x, body.pos.y, body.pos.z)
                }
            };
            let (x, z) = circle_at(vehicle.pose, local.0, local.2);
            let y = vehicle.pose.pos.y + local.1;
            assert!(
                (conn.pos.x - x).abs() <= 1e-3
                    && (conn.pos.y - y).abs() <= 1e-3
                    && (conn.pos.z - z).abs() <= 1e-3,
                "player {cid} is at {:?}, not at their place aboard at ({x}, {y}, {z}), {}",
                conn.pos,
                self.what()
            );
            assert!(
                !conn.vertical.airborne && !conn.swimming && !conn.is_flying(),
                "player {cid} falls, swims or flies aboard, {}",
                self.what()
            );
            assert!(conn.untouchable());
            let saved = conn.saved_pos();
            let (at, landed) = left_at(terrain, vehicle.kind, vehicle.pose, vehicle.set_down);
            assert!(
                fits(terrain, vehicle.kind.medium, saved)
                    && (saved.x - at.x).abs() <= EPS
                    && (saved.z - at.z).abs() <= EPS,
                "player {cid} aboard would be saved at {saved:?}, not at {at:?} (the vehicle \
                 landed: {landed}), {}",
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
            let own = self
                .connections
                .get(&cid)
                .map_or(MoveFrame::World, PerConnection::move_frame);
            let frame = match (self.habit[who].misframed, own) {
                (false, own) => own,
                (true, MoveFrame::World) => MoveFrame::Seat,
                (true, MoveFrame::Seat) => MoveFrame::Deck,
                (true, MoveFrame::Deck) => MoveFrame::World,
            };
            self.hear(
                cid,
                ClientWorldMsg::Move {
                    sequence,
                    direction,
                    // (The flag's rising edge asks for a jump: one every
                    // sixteen ticks, about as often as one can be taken.)
                    jumping: self.habit[who].jumps && self.tick.is_multiple_of(16),
                    yaw,
                    crouching: false,
                    frame,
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
        let mut dying: Vec<(ClientId, Option<(Vec3f, Medium)>)> = self
            .connections
            .iter()
            .filter(|(_, c)| c.hp <= 0.0 && !c.death_processed)
            .map(|(cid, c)| {
                let seat = c.aboard.and_then(|a| {
                    let v = self.vehicles.get(&a.vehicle)?;
                    let (at, _) = left_at(&self.terrain, v.kind, v.pose, v.set_down);
                    Some((at, v.kind.medium))
                });
                (*cid, seat)
            })
            .collect();
        dying.sort_unstable_by_key(|(cid, _)| *cid);
        if !dying.is_empty() {
            set_down_the_dying(&mut self.server, &mut self.connections, &self.terrain);
            for (cid, set_down) in dying {
                if let Some((spot, medium)) = set_down {
                    assert!(
                        self.connections
                            .get(&cid)
                            .is_some_and(|c| c.aboard.is_none()),
                        "player {cid} died in their seat, {}",
                        self.what()
                    );
                    self.judge_set_down(cid, spot, "died aboard", medium);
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
            .filter(|a| a.seat() == Some(HELM))
            .and_then(|a| self.vehicles.get(&a.vehicle))
        else {
            return Ok(None);
        };
        let pose = vehicle.pose;
        // A boat, half the time: across the nearest step in the water within
        // twenty metres, at a point six metres past the nearest wet point on
        // water at another level than its own.
        if vehicle.kind.medium == Medium::Water && u.ratio(1u8, 2u8)? {
            let own = self.terrain.water_level(pose.pos.x, pose.pos.z);
            let across = self
                .steps
                .iter()
                .filter(|(_, _, level)| own.is_some_and(|own| (own - level).abs() > 0.1))
                .map(|&(x, z, _)| (x, z, (x - pose.pos.x).hypot(z - pose.pos.z)))
                .filter(|(_, _, far)| *far > 0.5 && *far <= 20.0)
                .min_by(|a, b| a.2.total_cmp(&b.2));
            if let Some((x, z, far)) = across {
                let (ux, uz) = ((x - pose.pos.x) / far, (z - pose.pos.z) / far);
                let heading = (-ux).atan2(-uz);
                let yaw = rules::wrap_angle(
                    heading + f32::from(u.int_in_range(0..=7u8)?) * std::f32::consts::TAU / 8.0,
                );
                return Ok(Some(Mission {
                    plan: Plan::Ram,
                    x: x + ux * 6.0,
                    z: z + uz * 6.0,
                    yaw,
                    ticks: *u.choose(&[40u32, 80, 160])?,
                    waiting: 0,
                }));
            }
        }
        // An air vehicle, half the time: at the nearest wall of water within
        // eighty metres that it cannot climb in a tick (the long soak's find
        // of 2026-12-15; a lower one it may climb, and shows nothing). Down
        // onto the lower water a hull's length back from it, then level and
        // flat out across it, at a point six metres past it.
        if vehicle.kind.medium == Medium::Air && u.ratio(1u8, 2u8)? {
            let wall = self
                .walls_for(vehicle.kind)
                .into_iter()
                .map(|w| (w, (w.low.0 - pose.pos.x).hypot(w.low.1 - pose.pos.z)))
                .filter(|(_, far)| *far <= 80.0)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((wall, _)) = wall {
                if let Some(mission) = self.skim_at(u, vehicle.kind, pose.pos, wall)? {
                    return Ok(Some(mission));
                }
            }
        }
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
        // (A boat has no up: it is rowed at the point and nothing else.)
        let ram = u.ratio(1u8, 2u8)?;
        let plan = if ram || vehicle.kind.medium == Medium::Water {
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
            waiting: 0,
        }))
    }

    /// The walls of water a hull of `kind` cannot climb in a tick (a lower
    /// one it may climb, and shows nothing), each with a point a hull's
    /// length back from it on its lower water.
    fn walls_for(&self, kind: &VehicleKind) -> Vec<Wall> {
        let reach = kind.speed * TICK_DT.as_secs_f32();
        let extent = kind
            .hull
            .iter()
            .map(|c| (c.x * c.x + c.z * c.z).sqrt() + c.r)
            .fold(0.0, f32::max);
        let terrain = &self.terrain;
        self.steps
            .iter()
            .filter_map(|&(x, z, level)| {
                let (dx, dz) = WALL_LOOKS.into_iter().find(|&(dx, dz)| {
                    still_level(terrain, x + dx * STEP_LOOK, z + dz * STEP_LOOK)
                        .is_some_and(|high| high - level > reach + RISE + 0.01)
                })?;
                let low = (x - dx * (extent + 0.5), z - dz * (extent + 0.5));
                still_level(terrain, low.0, low.1)
                    .filter(|at| (at - level).abs() < 0.01)
                    .map(|_| Wall {
                        x,
                        z,
                        level,
                        dx,
                        dz,
                        low,
                    })
            })
            .collect()
    }

    /// A mission at `wall` for a hull of `kind` that starts at `from`: up a
    /// little over the higher of where it is and the water, across to over
    /// the wall's low point, down onto the lower water, then level and flat
    /// out at a point six metres past the wall, facing it or any eighth of a
    /// turn off it. None where the hull, so turned, would not lie wholly on
    /// the lower water there.
    fn skim_at(
        &self,
        u: &mut arbitrary::Unstructured,
        kind: &VehicleKind,
        from: Vec3f,
        wall: Wall,
    ) -> arbitrary::Result<Option<Mission>> {
        let reach = kind.speed * TICK_DT.as_secs_f32();
        let heading = (-wall.dx).atan2(-wall.dz);
        let yaw = rules::wrap_angle(
            heading + f32::from(u.int_in_range(0..=7u8)?) * std::f32::consts::TAU / 8.0,
        );
        let settled = Pose {
            pos: Vec3f {
                x: wall.low.0,
                y: wall.level,
                z: wall.low.1,
            },
            yaw,
        };
        if rules::hull_floor(&self.terrain, kind, settled) > wall.level + 0.01 {
            return Ok(None);
        }
        let over = from.y.max(wall.level) + 6.0;
        let far = (wall.low.0 - from.x).hypot(wall.low.1 - from.z);
        let legs = (over - from.y) + far + (over - wall.level);
        Ok(Some(Mission {
            plan: Plan::Skim {
                low: wall.low,
                level: wall.level,
                over,
            },
            x: wall.x + wall.dx * (STEP_LOOK + 6.0),
            z: wall.z + wall.dz * (STEP_LOOK + 6.0),
            yaw,
            ticks: (legs / reach).ceil() as u32 + 10 + *u.choose(&[40u32, 80, 160])?,
            waiting: 0,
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
                .filter(|a| a.seat() == Some(HELM))?;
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
                Plan::Skim { low, level, over } => {
                    let (lx, lz) = (low.0 - pose.pos.x, low.1 - pose.pos.z);
                    let to_low = (lx * lx + lz * lz).sqrt();
                    if pose.pos.y <= level + 0.05 {
                        // On the lower water: at the wall.
                        (toward(1.0), false)
                    } else if to_low > 0.05 && pose.pos.y < over && to_low > reach {
                        (
                            Vec3 {
                                x: 0.0,
                                y: 1.0,
                                z: 0.0,
                            },
                            false,
                        )
                    } else if to_low > 0.05 {
                        let pace = (to_low / reach).min(1.0) / to_low;
                        (
                            Vec3 {
                                x: lx * pace,
                                y: 0.0,
                                z: lz * pace,
                            },
                            false,
                        )
                    } else {
                        (
                            Vec3 {
                                x: 0.0,
                                y: -1.0,
                                z: 0.0,
                            },
                            false,
                        )
                    }
                }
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
                    waiting: 0,
                    ..mission
                });
                if down {
                    self.report.perched += 1;
                } else if matches!(mission.plan, Plan::Ram) {
                    self.report.rammed += 1;
                } else if let Plan::Skim { level, .. } = mission.plan {
                    if self
                        .connections
                        .get(&WHO[who])
                        .and_then(|c| c.aboard)
                        .and_then(|a| self.vehicles.get(&a.vehicle))
                        .is_some_and(|v| v.pose.pos.y <= level + 0.05)
                    {
                        self.report.skimmed += 1;
                    }
                }
                Some((direction, mission.yaw))
            }
            None => {
                self.mission[who] = mission
                    .waiting
                    .checked_sub(1)
                    .map(|waiting| Mission { waiting, ..mission });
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
                if let Some(a) = conn.aboard {
                    let medium = self
                        .vehicles
                        .get(&a.vehicle)
                        .map_or(Medium::Air, |v| v.kind.medium);
                    assert!(
                        fits(&self.terrain, medium, saved),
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

    /// A port to the water's edge or into it: one of the basin's wet points,
    /// or a few metres off one. Nothing where the basin is dry.
    fn port_to_water(
        &mut self,
        u: &mut arbitrary::Unstructured,
        who: usize,
    ) -> arbitrary::Result<()> {
        if self.wet.is_empty() {
            return Ok(());
        }
        let (x, z) = match u.int_in_range(0..=5u8)? {
            0 | 1 if !self.steps.is_empty() => {
                let (x, z, _) = self.steps[u.choose_index(self.steps.len())?];
                (x, z)
            }
            2 if !self.by_piles.is_empty() => self.by_piles[u.choose_index(self.by_piles.len())?],
            _ => self.wet[u.choose_index(self.wet.len())?],
        };
        let angle = f32::from(u.int_in_range(0..=15u8)?) * std::f32::consts::TAU / 16.0;
        let off = *u.choose(&[0.0f32, 0.0, 1.5, 3.0, 5.0])?;
        self.port(who, (x + angle.cos() * off, z + angle.sin() * off));
        Ok(())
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

/// Whether a course is run with jumps, and with Moves made for a place their
/// sender is not in.
fn draw_habit(u: &mut arbitrary::Unstructured) -> arbitrary::Result<Habit> {
    Ok(Habit {
        jumps: u.ratio(1u8, 3u8)?,
        misframed: u.ratio(1u8, 16u8)?,
    })
}

fn play(u: &mut arbitrary::Unstructured, v: &mut Voyage) -> arbitrary::Result<()> {
    while v.tick < MAX_VOYAGE_TICKS {
        let who = u.int_in_range(0..=N - 1)?;
        let cid = WHO[who];
        match u.int_in_range(0..=33u8)? {
            // Steer for a while: a helm's flies its vehicle, a walker's
            // walks (on the ground or on a deck), a passenger's does
            // nothing.
            0..=5 => {
                let (direction, yaw) = draw_steer(u)?;
                v.course[who] = Some((direction, yaw, u.int_in_range(1..=60u32)?));
                v.habit[who] = draw_habit(u)?;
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
            // The deed, used: a vehicle, or the vehicle put away. The one
            // with the boat's is brought to the water first, half the time.
            9..=11 => {
                let on_foot = v.connections.get(&cid).is_some_and(|c| c.aboard.is_none());
                if who == BOATMAN && on_foot && u.ratio(3u8, 4u8)? {
                    v.port_to_water(u, who)?;
                }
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
                    .filter(|id| v.vehicles.get(id).is_some_and(|veh| !veh.is_full()))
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
                // Someone in the water within a boat's reach asks from where
                // they swim.
                let swims_beside = v.vehicles.get(&vehicle).is_some_and(|veh| {
                    v.connections.get(&cid).is_some_and(|c| {
                        c.swimming && hull_gap(veh.kind, veh.pose, c.pos) <= veh.kind.boarding_reach
                    })
                });
                if let Some(at) = beside.filter(|_| on_foot && !swims_beside) {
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
                let seat =
                    *u.choose(&[ANY_SEAT, ANY_SEAT, ANY_SEAT, 0, 1, 2, 3, 7, ON_DECK, 200])?;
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
            // A vehicle of one of the soak's own kinds, under them (a boat:
            // beside them, brought to the water first half the time).
            25 => {
                let kinds = soak_kinds();
                if !kinds.is_empty() {
                    let kind = &kinds[u.choose_index(kinds.len())?];
                    let on_foot = v.connections.get(&cid).is_some_and(|c| c.aboard.is_none());
                    if kind.medium == Medium::Water && on_foot && u.ratio(1u8, 2u8)? {
                        v.port_to_water(u, who)?;
                    }
                    v.soak_summons.push((cid, kind));
                }
            }
            // Brought to the water.
            26 => v.port_to_water(u, who)?,
            // The fast boat on the slant at the tarn's wall: its owner put a
            // little short of the wall on one of its four slants, inside
            // the tarn or outside, the boat launched round them and rowed
            // straight at the wall by a step as long as one piece of its
            // way. The points a hull is read at are a cross along the
            // world's axes, so on the slant such a step has room for the
            // wall between where the cross was and where it is next.
            28 => {
                let skiff = soak_kinds().iter().find(|k| k.id == "soak_skiff");
                if let (Some(kind), Some((cx, cz, reach))) = (skiff, v.tarn) {
                    let bearing = std::f32::consts::FRAC_PI_4
                        + f32::from(u.int_in_range(0..=3u8)?) * std::f32::consts::FRAC_PI_2;
                    let (nx, nz) = (bearing.cos(), bearing.sin());
                    let way: f32 = if u.ratio(1u8, 2u8)? { 1.0 } else { -1.0 };
                    let small = kind.hull.iter().map(|c| c.r).fold(f32::INFINITY, f32::min);
                    let short = small * (0.66 + f32::from(u.int_in_range(0..=17u8)?) * 0.01);
                    let step = small * (1.43 + f32::from(u.int_in_range(0..=13u8)?) * 0.005);
                    let pace = step / (kind.speed * TICK_DT.as_secs_f32());
                    let d = reach - way * short;
                    if v.connections.get(&cid).is_some_and(|c| c.aboard.is_none()) {
                        v.port(who, (cx + nx * d, cz + nz * d));
                    }
                    v.soak_summons.push((cid, kind));
                    let direction = Vec3 {
                        x: nx * way * pace,
                        y: 0.0,
                        z: nz * way * pace,
                    };
                    v.course[who] = Some((direction, 0.0, u.int_in_range(1..=3u32)?));
                    v.mission[who] = None;
                }
            }
            // The slow barge at a wall of water it cannot climb in a tick
            // (the long soak's find of 2026-12-15): summoned under its owner
            // on foot, flown up and across to over the lower water, set down
            // on it and pushed level at the wall. Flown to its end here (the
            // others going on with what they were at): it takes a few hundred
            // ticks, which the next things drawn for this player would cut
            // short nearly every time.
            29 => {
                let barge = soak_kinds().iter().find(|k| k.id == "soak_barge");
                let on_foot = v
                    .connections
                    .get(&cid)
                    .filter(|c| c.aboard.is_none())
                    .map(|c| c.pos);
                if let (Some(kind), Some(at)) = (barge, on_foot) {
                    let walls = v.walls_for(kind);
                    if !walls.is_empty() {
                        let wall = walls[u.choose_index(walls.len())?];
                        if let Some(mission) = v.skim_at(u, kind, at, wall)? {
                            v.soak_summons.push((cid, kind));
                            v.mission[who] = Some(Mission {
                                waiting: 2,
                                ..mission
                            });
                            v.course[who] = None;
                            v.habit[who] = Habit::default();
                            while v.mission[who].is_some() && v.tick < MAX_VOYAGE_TICKS {
                                v.tick_once();
                            }
                        }
                    }
                }
            }
            // A party on a deck: a vehicle with one (the soak's two, and the
            // shipped ones) is summoned under this player (a boat on the
            // water, brought to it first), the
            // others on foot are brought beside it and come aboard, and each
            // of them sets off across the deck while its owner steers it.
            30 | 31 => {
                let decked: Vec<&'static VehicleKind> = soak_kinds()
                    .iter()
                    .chain(crate::world::vehicles::kinds())
                    .filter(|k| k.deck.is_some())
                    .collect();
                if decked.is_empty() {
                    continue;
                }
                let kind = decked[u.choose_index(decked.len())?];
                let on_foot = |v: &Voyage, c: &ClientId| {
                    v.connections.get(c).is_some_and(|c| c.aboard.is_none())
                };
                if kind.medium == Medium::Water && on_foot(v, &cid) {
                    v.port_to_water(u, who)?;
                }
                v.soak_summons.push((cid, kind));
                let (direction, yaw) = draw_steer(u)?;
                v.course[who] = Some((direction, yaw, u.int_in_range(20..=60u32)?));
                v.habit[who] = Habit::default();
                v.mission[who] = None;
                v.tick_once();
                let ship = v
                    .vehicles
                    .values()
                    .find(|veh| veh.owner == cid && veh.kind.deck.is_some())
                    .map(|veh| (veh.id, veh.kind, veh.pose));
                if let Some((vehicle, kind, pose)) = ship {
                    let feet: Vec<(f32, f32)> = kind
                        .deck
                        .iter()
                        .flat_map(|d| d.gangways.iter())
                        .map(|g| circle_at(pose, g.ground.x, g.ground.z))
                        .collect();
                    for (other, guest) in WHO.into_iter().enumerate() {
                        if !on_foot(v, &guest) || feet.is_empty() || u.ratio(1u8, 4u8)? {
                            continue;
                        }
                        v.port(other, feet[u.choose_index(feet.len())?]);
                        v.hear(
                            guest,
                            ClientWorldMsg::Board {
                                vehicle,
                                seat: *u.choose(&[ANY_SEAT, ON_DECK])?,
                            },
                        );
                        let (direction, yaw) = draw_steer(u)?;
                        v.course[other] = Some((direction, yaw, u.int_in_range(10..=60u32)?));
                        v.habit[other] = draw_habit(u)?;
                        v.mission[other] = None;
                    }
                }
            }
            // Another place aboard: up out of a seat, or into one near; or,
            // on a deck, down on it for a while.
            32 | 33 => {
                let vehicle = v
                    .connections
                    .get(&cid)
                    .and_then(|c| c.aboard)
                    .map(|a| a.vehicle);
                let on_deck = v
                    .connections
                    .get(&cid)
                    .and_then(|c| c.aboard)
                    .is_some_and(|a| a.on_deck().is_some());
                if on_deck && u.ratio(1u8, 3u8)? {
                    v.course[who] = None;
                    v.mission[who] = None;
                    v.hear(cid, ClientWorldMsg::Sit);
                    v.tick_once();
                    continue;
                }
                if let Some(vehicle) = vehicle {
                    let seat = *u.choose(&[ON_DECK, ON_DECK, ANY_SEAT, ANY_SEAT, 0, 1])?;
                    v.hear(cid, ClientWorldMsg::Board { vehicle, seat });
                }
                let (direction, yaw) = draw_steer(u)?;
                v.course[who] = Some((direction, yaw, u.int_in_range(1..=60u32)?));
                v.habit[who] = draw_habit(u)?;
            }
            // The fast boat: launched at the water and, three times in four,
            // rowed off at once flat out (its step tested in pieces all the
            // way, past whatever stands in the water and up to whatever
            // step is in it).
            _ => {
                if let Some(kind) = soak_kinds().iter().find(|k| k.id == "soak_skiff") {
                    let on_foot = v.connections.get(&cid).is_some_and(|c| c.aboard.is_none());
                    if on_foot {
                        v.port_to_water(u, who)?;
                    }
                    v.soak_summons.push((cid, kind));
                    if u.ratio(3u8, 4u8)? {
                        let heading =
                            f32::from(u.int_in_range(0..=15u8)?) * std::f32::consts::TAU / 16.0;
                        // (Now and then at the pace of one piece of its way
                        // a tick: the longest step tested once.)
                        let pace = *u.choose(&[1.0f32, 1.0, 1.0, 0.3])?;
                        let direction = Vec3 {
                            x: heading.cos() * pace,
                            y: 0.0,
                            z: heading.sin() * pace,
                        };
                        v.course[who] = Some((direction, heading, u.int_in_range(3..=40u32)?));
                        v.mission[who] = None;
                    }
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
    // The water a swimmer reaches, 2.5 m apart.
    let mut wet = Vec::new();
    let (min_x, min_z) = terrain.min_corner();
    let extent = terrain.grid_size() as f32 * terrain.cell_size();
    let steps = (extent / 2.5) as usize;
    for iz in 0..=steps {
        for ix in 0..=steps {
            let (x, z) = (min_x + ix as f32 * 2.5, min_z + iz as f32 * 2.5);
            if terrain.water_level(x, z).is_some() && terrain.flight_map().landable(x, z) {
                wet.push((x, z));
            }
        }
    }
    // What stands in the water or over it; the wet points with one of
    // those within five metres; and the wet points with still water at
    // another level 2.5 m off.
    let piles: Vec<(f32, f32)> = (0..terrain.obstacles().len())
        .filter_map(|i| terrain.obstacles().prism(i))
        .map(|p| {
            let n = p.corners.len().max(1) as f32;
            (
                p.corners.iter().map(|c| c.x).sum::<f32>() / n,
                p.corners.iter().map(|c| c.z).sum::<f32>() / n,
            )
        })
        .filter(|(x, z)| terrain.water_level(*x, *z).is_some())
        .collect();
    // (Two still waters: the tarn is the one written first.)
    let tarn = match terrain.waters().list() {
        [first, _, ..] => Some((first.center[0], first.center[1], first.radius * WATER_REACH)),
        _ => None,
    };
    let by_piles: Vec<(f32, f32)> = wet
        .iter()
        .copied()
        .filter(|&(x, z)| {
            piles
                .iter()
                .any(|(px, pz)| (px - x).abs() <= 5.0 && (pz - z).abs() <= 5.0)
        })
        .collect();
    let steps: Vec<(f32, f32, f32)> = wet
        .iter()
        .filter(|(x, z)| water_step_near(&terrain, *x, *z, 2.5))
        .filter_map(|&(x, z)| terrain.water_level(x, z).map(|level| (x, z, level)))
        .collect();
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
        habit: [Habit::default(); N],
        mission: [None; N],
        requests: Vec::new(),
        asked_off: [false; N],
        used_deed: [false; N],
        soak_summons: Vec::new(),
        saved: [None; N],
        wet,
        steps,
        by_piles,
        piles,
        tarn,
        hurt_at: [None; N],
        changed_at: [None; N],
        left_at: [None; N],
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

    fn unhex(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks(2)
            .filter_map(|pair| {
                std::str::from_utf8(pair)
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .collect()
    }

    /// Voyages a long run of the soak stopped on, kept and played in every
    /// run. (A change to what a voyage draws from its bytes makes them other
    /// voyages; they must keep the rules whatever they are.)
    ///
    /// The first, voyage 12,654 of sixty thousand on 2026-12-22, stopped on
    /// the soak's own rule and not on the game: a body that had landed on the
    /// edge of a top 0.85 m over the airship's deck ran clear of it and was
    /// set down on the deck in that tick, on its feet, as the ground's rule
    /// sets a body down a drop within its reach (`fall::max_drop`). The soak
    /// had allowed 0.7 m, a fall's worst tick.
    #[test]
    fn the_voyages_the_soak_found_keep_the_rules() {
        const FOUND: [&[&str]; 1] = [&[
            "a47b6c45c323643402416e783b29154bd6c8672852bf4dafe2a3318d3641818f93ad219d7c4c05b7fce4945da02eb81a",
            "6aced882170679d0312f08d6ea1c9b760737a075fe140597163fad6dab36ccd158f97e3347a4dd164c0fc8ac7e5a35f1",
            "c63447108a3b64497b61b68153665fccf7b1b6cb4a2cf932840e7f93f94a7b7359384a1baf5a2643600c81baf5b118f0",
            "5a948cec424b4df3bcdc549dfc65d79b6b24f7c62e7fd005dbb8fab30d222d72e4d768cd5188aab8c8b0094f991c31cf",
            "5e28251389dc57e9241dba5aed423169fe0808fd12042171242a9c829cbdddf706a27730859d72615ecd095bced34bc2",
            "0d472dffe5ce169cc4c007d9cf28c97eb9312aa3c056f99b4d1b648bff3c1f124024b6a155613a87cc012f7bce1b0420",
            "9376d4cc505f3b3dd0317fecf2b6f31ef751cbc547a411f0b5756c6ab7a5eb47419e38b8b3bb516764405e257a3dfafe",
            "84a181cb960c705c6cfb560e3ca72b0f4c69f11b4a10a9ad482ae35ff8747e6a067a8b55b49755949b945e4391b27a53",
            "19bea63cbfaabb0d4ad51b2bf50d7eebd254db726a13fa63d2cadc7638b1519b7a7c6ce5eb28493363001fcb2c3f3908",
            "8d24d894f944bb573c694e15863c70bff4ddfd363b75c8ddc58e6ec14f73e879397c8dcfbe0f44745d8e96c419eed8c3",
            "44bffc34f55723bcd5b875b2ddc953b092a8b576c0889112f4574e6cfdb8c51d1d0aed3df79152c8744bc9bfb2a926ef",
            "e40de21c6a0026d3b8db0878ec7623cda7979106a55d8c3956ab5db0015bc324e3dfb623fe42cac590f7e4916681e45b",
            "e83df056f528efe90d3dc03f42a44079c87ec5e8a06a7523903f4dd68401cc5cf18cef19608ae4192139140dd39591d5",
            "6c379edb929a72719016ff8838af760bfbc32b8db595750d86e460e128b11000458472f1ee7ea290f46b6a7e02cc892c",
            "874b79a7229c5b188f20ee555635cd31a334ce5cc5b0ce9590a41441de774112b6489244479ed31b31ccd7efd7934902",
            "2d023e87292c87457554c1ff2b3f0c4785376ce2da16f028684ad5e6aac37da20dcf64ea1156b00ca06b8d0290bb7ffb",
            "a838618f55785f05dca6c8c7db71f4fb42d8a683bd71163ef70960a521e6f37713f32a082fef97451c37387c29c9e25a",
            "c26c2f8e73bbb41ab36517fb55a1f56a065895e6b93c0380be4e4766b80cde401324d10f3dcf7385e3d4806af72a503c",
            "258aa4684856359363b38343a563e7c6e20a5a8883ecfc21481f9ac2fa1757d7ecea87b0cff2f6863baa05751374f05b",
            "7afc40eb5470def0825db2d96d0a3b6bab413c67de7d",
        ]];
        for rows in FOUND {
            super::vehicle_voyage(&unhex(&rows.concat()));
        }
    }

    /// The soak's own six kinds pass the table's load rules (a kind that
    /// did not would never be flown, and the soak would say nothing).
    #[test]
    fn the_soaks_own_kinds_load() {
        let kinds = super::soak_kinds();
        assert_eq!(
            kinds.len(),
            6,
            "{:?}",
            crate::world::vehicles::parse(super::SOAK_KINDS)
        );
    }

    /// Random voyages (above) through the real vehicle steps, the real
    /// handler and the real body step: in every tick of every one each
    /// vehicle is where a vehicle may be (a boat afloat) and went no further
    /// than its kind allows (and a river carries a boat) through nothing
    /// solid, seats and bodies agree, a seat was taken only by someone who
    /// might, and whoever left one is on the ground at a landing spot (from
    /// a boat: in the water where it lay), unhurt unless they let their own
    /// deed go in the air.
    /// More on request, the first four hundred the same ones:
    /// `PD_SOAK_VOYAGES=20000 cargo test --release random_voyages`. A failure
    /// prints the voyage's bytes; `PD_SOAK_VOYAGE_HEX=<bytes>` plays that one
    /// alone.
    #[test]
    fn random_voyages_never_break_the_rules_of_a_vehicle() {
        if let Ok(asked) = std::env::var("PD_SOAK_VOYAGE_HEX") {
            super::vehicle_voyage(&unhex(&asked));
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
        // refused and nothing ended; nor if no hull was flown level at a
        // wall of water; nor if no boat was launched, rowed, carried by a
        // river, held, swum to and left into the water, rowed further than
        // one piece of its step, or rowed beside a step in the water and
        // beside something standing in it; nor if no deck was come aboard
        // of, walked under way, jumped, sat and crowded on, held anyone,
        // or was left by a gangway. (About a third of what
        // four hundred voyages do: a change to what a voyage draws moves
        // every count, some by half.)
        let enough = total.ticks > 300_000
            && total.summons > 300
            && total.boards > 20
            && total.seat_moves > 5
            && total.disembarks > 35
            && total.put_away > 60
            && total.deed_lost > 90
            && total.owner_gone > 14
            && total.idle > 70
            && total.set_down > 80
            && total.fell > 7
            && total.flown > 6_000
            && total.held > 4_000
            && total.carried > 40
            && total.high > 7_000
            && total.came_to_rest > 5
            && total.long_hulls > 1_500
            && total.over_water > 450
            && total.ported_off > 110
            && total.died_aboard > 25
            && total.quit_aboard > 8
            && total.refused > 35
            && total.turned_away > 700
            && total.rammed > 1_000
            && total.perched > 180
            && total.skimmed > 40
            && total.across > 70
            && total.struck > 90
            && total.launches > 100
            && total.rowed > 2_000
            && total.boat_held > 1_700
            && total.drifted > 1_300
            && total.on_a_river > 5_000
            && total.swam_aboard > 6
            && total.into_the_water > 50
            && total.long_rows > 800
            && total.by_a_step > 170
            && total.by_a_pile > 500
            && total.came_aboard > 110
            && total.got_up > 10
            && total.sat_down > 7
            && total.by_gangway > 30
            && total.walked > 3_000
            && total.walked_under_way > 1_200
            && total.deck_held > 2_500
            && total.on_a_top > 700
            && total.deck_jumps > 90
            && total.full_decks > 1_500
            && total.sat_on_deck > 60
            && total.misframed > 5_000;
        assert!(
            enough,
            "the voyages did not go where the rules bite: {total:?}"
        );
    }
}
