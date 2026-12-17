//! Vehicles in the world (the client repo's docs/design/vehicles.md, slices
//! 1a and 1b: seats, in the air and on the water). Three steps of the tick:
//!
//! - `apply_requests` (step 4hh-vehicle, after the consumables, where a
//!   deed's use is queued): a deed summons its vehicle or puts it away, a
//!   player takes a seat, changes seat or leaves;
//! - `run_vehicles` (step 4z, just before the movement step): seats and
//!   bodies are made to agree, a vehicle whose owner or deed is gone or that
//!   stood empty too long ends, each driven vehicle takes its step
//!   (`world/vehicles.rs`, `step`), and everyone aboard is put where their
//!   seat is;
//! - `fan_out_vehicles` (step 5m, after the pose relay): who is aboard what
//!   is told when it changes, and each vehicle's position is fanned.
//!
//! What keeps it honest (the design's sections 3.7 and 5):
//!
//! - Nobody takes a seat in a fight, from the air, while held, from out of
//!   reach or through a wall (nor from the water, except a boat's), and
//!   taking one settles the world round them as a takeoff does (every mob
//!   forgets them, what they left ticking ends, their pet stands down).
//! - Nobody leaves a vehicle to wherever their seat happens to be. A body is
//!   set down only on a spot its vehicle's medium answered for
//!   (`set_down_spot`: bare ground a foot reaches under an air vehicle, water
//!   a swimmer reaches under a boat): under the vehicle when it is over one
//!   (`Disembark`; an air vehicle low over it), else the vehicle's set-down
//!   spot, the last such spot its middle passed over. `Obstacles::place` is
//!   never used for it.
//! - Every server move of a body takes it off its vehicle first
//!   (`PerConnection::teleport_to`), a death sets it down before the corpse
//!   is made (`set_down_the_dying`), and a save writes the set-down spot.
//! - A vehicle is its owner's deed: with the deed out of the owner's
//!   holdings, or the owner out of the world, it ends, and everyone aboard
//!   is set down. One vehicle a player.

use super::*;
use crate::world::connection::Aboard;
use crate::world::terrain::Terrain;
use crate::world::vehicles::{self as rules, Medium, Pose, Vehicle, VehicleKind, HELM};
use crate::world::{fall, VEHICLE_CHANGE_COOLDOWN, VEHICLE_COMBAT_LOCKOUT, VEHICLE_LAND_HEIGHT};
use protocol::world::ANY_SEAT;

/// The refusal for taking a seat, or summoning a vehicle, in a fight.
pub(crate) const IN_COMBAT: &str = "You cannot board in the middle of a fight.";
/// The refusals `Disembark` gives over a place nobody may be set down on.
pub(crate) const TOO_HIGH: &str = "You are too high to get off. Fly lower first.";
pub(crate) const NO_LANDING: &str = "You cannot get off here.";
const WAIT: &str = "You must wait a moment.";
const NO_ROOM_TO_CLIMB_OUT: &str = "There is no room to climb out here.";
/// The refusal for taking a seat from swimming depth in anything but a boat.
pub(crate) const FROM_WATER: &str = "You cannot board from the water.";
/// The one answer to a `Board` for a vehicle that is not there and for one
/// that is out of reach (`board`).
pub(crate) const NOTHING_IN_REACH: &str = "There is nothing in reach to board.";

/// The pieces of the world the vehicle steps touch. A struct, so the soak
/// (world/fuzzing/vehicles.rs) drives the same functions the tick does.
pub(in crate::world) struct VehicleParts<'a> {
    pub server: &'a mut RenetServer,
    pub connections: &'a mut HashMap<ClientId, PerConnection>,
    pub enemies: &'a mut HashMap<EntityId, Entity>,
    pub vehicles: &'a mut HashMap<EntityId, Vehicle>,
    pub aoi: &'a AoiGrid,
    pub terrain: &'a Terrain,
}

/// Why a vehicle ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// Its owner used the deed again.
    PutAway,
    /// Its deed left its owner's holdings (sold, traded, banked, lost with
    /// a death).
    DeedLost,
    /// Its owner left the world.
    OwnerGone,
    /// It stood empty for its kind's `park_secs`.
    Idle,
}

pub(super) fn apply_requests(
    world: &mut WorldState,
    q: &mut Intents,
    now: Instant,
    in_world: &[ClientId],
) {
    if q.vehicle_requests.is_empty() {
        return;
    }
    let requests = std::mem::take(&mut q.vehicle_requests);
    let WorldState {
        server,
        connections,
        enemies,
        vehicles,
        aoi,
        terrain,
        ..
    } = world;
    apply_vehicle_requests(
        &mut VehicleParts {
            server,
            connections,
            enemies,
            vehicles,
            aoi,
            terrain,
        },
        requests,
        now,
        in_world,
    );
}

pub(super) fn run_vehicles(world: &mut WorldState, now: Instant, dt: f32, in_world: &[ClientId]) {
    let WorldState {
        server,
        connections,
        enemies,
        vehicles,
        aoi,
        terrain,
        ..
    } = world;
    step_vehicles(
        &mut VehicleParts {
            server,
            connections,
            enemies,
            vehicles,
            aoi,
            terrain,
        },
        now,
        dt,
        in_world,
    );
}

pub(super) fn fan_out_vehicles(world: &mut WorldState, now: Instant, in_world: &[ClientId]) {
    let WorldState {
        server,
        connections,
        enemies,
        vehicles,
        aoi,
        terrain,
        ..
    } = world;
    relay_vehicles(
        &mut VehicleParts {
            server,
            connections,
            enemies,
            vehicles,
            aoi,
            terrain,
        },
        now,
        in_world,
    );
}

/// The players in the world who can see something in `cell`.
fn viewers(
    connections: &HashMap<ClientId, PerConnection>,
    aoi: &AoiGrid,
    in_world: &[ClientId],
    cell: aoi::Cell,
) -> Vec<ClientId> {
    in_world
        .iter()
        .copied()
        .filter(|cid| {
            connections
                .get(cid)
                .is_some_and(|c| aoi.can_see(c.aoi_cell, cell))
        })
        .collect()
}

/// Whether a mob hunts this player: it targets them or holds hate for them.
fn is_hunted(enemies: &HashMap<EntityId, Entity>, cid: ClientId) -> bool {
    let id = cid as EntityId;
    enemies.values().any(|e| {
        e.is_alive() && e.owner.is_none() && (e.target == Some(id) || e.threat.contains_key(&id))
    })
}

/// Why this player may not take a seat (or summon a vehicle) now, whatever
/// the vehicle, if they may not: dead, flying, in a fight (a blow dealt or
/// taken, or a hostile spell cast, inside `VEHICLE_COMBAT_LOCKOUT`, or a mob
/// that hunts them, `hunted`), falling, unable to move, or inside the
/// `VEHICLE_CHANGE_COOLDOWN` of their last seat change. (A swimmer is refused
/// by everything but a boat: `water_refusal`, asked once the vehicle is
/// known.)
pub(in crate::world) fn board_refusal(
    conn: &PerConnection,
    hunted: bool,
    now: Instant,
) -> Option<&'static str> {
    let recent = |t: Option<Instant>, window: std::time::Duration| {
        t.is_some_and(|t| now.saturating_duration_since(t) < window)
    };
    if conn.hp <= 0.0 || conn.death_processed {
        Some("You cannot do that while dead.")
    } else if conn.is_flying() {
        Some(handlers::FLYING_REFUSAL)
    } else if hunted
        || recent(conn.last_damaged_at, VEHICLE_COMBAT_LOCKOUT)
        || recent(conn.last_attack_at, VEHICLE_COMBAT_LOCKOUT)
        || recent(conn.last_hostile_cast_at, VEHICLE_COMBAT_LOCKOUT)
    {
        Some(IN_COMBAT)
    } else if conn.vertical.airborne {
        Some("You cannot board while falling.")
    } else if buffs::is_rooted(&conn.active_buffs)
        || buffs::is_stunned(&conn.active_buffs)
        || buffs::is_mezzed(&conn.active_buffs)
    {
        Some("You cannot move.")
    } else if recent(conn.vehicle_changed_at, VEHICLE_CHANGE_COOLDOWN) {
        Some(WAIT)
    } else {
        None
    }
}

/// A swimmer takes a seat in a boat and in nothing else. Asked only of a
/// vehicle in reach (or of the swimmer's own deed), so the answer tells
/// nothing about a vehicle that is not.
pub(in crate::world) fn water_refusal(
    conn: &PerConnection,
    kind: &VehicleKind,
) -> Option<&'static str> {
    (conn.swimming && kind.medium != Medium::Water).then_some(FROM_WATER)
}

/// `spot` if a body may still be set down on it (asked again at the moment
/// of use: the spot of the vehicle's medium when it is known, an air
/// vehicle's on the ground and a boat's in the water; either when it is
/// not), else the town's arrival point with an error in the log: the ground
/// and the water do not change, so a spot that answered once answers again,
/// and this is a guard against a bug, not a path a player can take.
fn checked_set_down(terrain: &Terrain, medium: Option<Medium>, spot: Vec3f) -> Vec3f {
    let found = match medium {
        Some(m) => rules::set_down_spot(terrain, m, spot.x, spot.z),
        None => rules::landing_spot(terrain, spot.x, spot.z)
            .or_else(|| rules::water_spot(terrain, spot.x, spot.z)),
    };
    found.unwrap_or_else(|| {
        tracing::error!(
            x = spot.x,
            z = spot.z,
            "a vehicle's set-down spot is no spot to set a body down; the starter spawn is used"
        );
        terrain.ground_vec(crate::world::STARTER_SPAWN)
    })
}

/// Put a body that is aboard a vehicle on the ground at `spot`: off the
/// vehicle (`teleport_to` clears its seat on the body's side; the vehicle's
/// side is cleared by the caller, or by the next vehicle step), standing,
/// and told with a `Teleport`, which is what takes its client out of its
/// seat's place.
fn set_down(server: &mut RenetServer, cid: ClientId, conn: &mut PerConnection, spot: Vec3f) {
    conn.teleport_to(spot);
    handlers::send_teleport(server, cid, spot);
}

/// A body that is dying aboard a vehicle is set down first, at the vehicle's
/// set-down spot: the corpse lies where the body is, and under an airship
/// that could be a crag's top or the mountains past the zone's edge (the
/// design's section 3.7). The death sweep calls it before it reads where
/// anyone died.
pub(in crate::world) fn set_down_the_dying(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    terrain: &Terrain,
) {
    for (cid, conn) in connections.iter_mut() {
        if conn.hp <= 0.0 || conn.corpse_pending {
            if let Some(a) = conn.aboard {
                set_down(
                    server,
                    *cid,
                    conn,
                    checked_set_down(terrain, None, a.set_down),
                );
            }
        }
    }
}

/// Seat `cid` in `seat` of `vehicle`: the body goes where the seat is, and
/// stops whatever it was doing on foot.
fn take_seat(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    in_world: &[ClientId],
    cid: ClientId,
    vehicle: &mut Vehicle,
    seat: u8,
    now: Instant,
) {
    let (Some(conn), Some(place), Some(slot)) = (
        connections.get_mut(&cid),
        vehicle.kind.seats.get(seat as usize),
        vehicle.seats.get_mut(seat as usize),
    ) else {
        return;
    };
    *slot = Some(cid);
    vehicle.empty_since = None;
    conn.aboard = Some(Aboard {
        vehicle: vehicle.id,
        seat,
        vehicle_pos: vehicle.pose.pos,
        set_down: vehicle.set_down,
    });
    conn.pos = vehicle.pose.seat(place);
    conn.vertical = fall::Vertical::default();
    conn.is_sitting = false;
    conn.swimming = false;
    conn.jump_wanted = false;
    // What the body was walking toward is no steer: the helm reads the next
    // Move, which the handler takes as a driver's.
    conn.latest_direction = Vec3f::ZERO;
    conn.last_attacked_enemy = None;
    conn.last_attacked_at = None;
    conn.vehicle_changed_at = Some(now);
    // Taking a seat is a move: it ends a hide or a feign death.
    if buffs::end_on_move(&mut conn.active_buffs) {
        handlers::fan_out_buff_snapshot(server, in_world, conn);
    }
}

pub(in crate::world) fn apply_vehicle_requests(
    parts: &mut VehicleParts<'_>,
    requests: Vec<VehicleRequest>,
    now: Instant,
    in_world: &[ClientId],
) {
    let mut boarded: Vec<ClientId> = Vec::new();
    for request in requests {
        match request {
            VehicleRequest::UseDeed { cid, item } => {
                use_deed(parts, cid, item, now, in_world, &mut boarded)
            }
            VehicleRequest::Board { cid, vehicle, seat } => {
                board(parts, cid, vehicle, seat, now, in_world, &mut boarded)
            }
            VehicleRequest::Disembark { cid } => disembark(parts, cid, now),
        }
    }
    // Taking a seat settles the world round the boarder as a takeoff does:
    // every mob forgets them, what they left ticking ends, their pet stands
    // down and their song stops. A vehicle is no way to keep a fight going
    // from where nothing can answer.
    if !boarded.is_empty() {
        spawning::settle_takeoffs(
            &mut *parts.server,
            &mut *parts.connections,
            &mut *parts.enemies,
            in_world,
            boarded,
        );
    }
}

/// A deed used: with no vehicle of the user's out, it summons its vehicle
/// where they stand and seats them at the helm; with its own vehicle out,
/// it puts the vehicle away (everyone aboard is set down). One vehicle a
/// player: another deed is refused while one is out.
fn use_deed(
    parts: &mut VehicleParts<'_>,
    cid: ClientId,
    item: &'static crate::world::items::Item,
    now: Instant,
    in_world: &[ClientId],
    boarded: &mut Vec<ClientId>,
) {
    let Some(kind) = item.vehicle() else {
        return;
    };
    let out = parts
        .vehicles
        .values()
        .find(|v| v.owner == cid)
        .map(|v| (v.id, v.deed));
    match out {
        Some((_, deed)) if deed != item.path => {
            handlers::send_refusal(
                &mut *parts.server,
                cid,
                "You already have a vehicle out. Put it away first.",
            );
        }
        Some((vid, _)) => put_away(parts, cid, vid, now, in_world),
        None => summon(parts, cid, item, kind, now, in_world, boarded),
    }
}

fn summon(
    parts: &mut VehicleParts<'_>,
    cid: ClientId,
    item: &'static crate::world::items::Item,
    kind: &'static VehicleKind,
    now: Instant,
    in_world: &[ClientId],
    boarded: &mut Vec<ClientId>,
) {
    let hunted = is_hunted(parts.enemies, cid);
    let Some(conn) = parts.connections.get(&cid) else {
        return;
    };
    let refusal = if conn.aboard.is_some() {
        Some(handlers::ABOARD_REFUSAL)
    } else {
        board_refusal(conn, hunted, now).or_else(|| water_refusal(conn, kind))
    };
    if let Some(why) = refusal {
        handlers::send_refusal(&mut *parts.server, cid, why);
        return;
    }
    let pose = match kind.medium {
        // It appears where its owner stands: on a spot a body may be set
        // down on (which is also where everyone aboard goes if it ends
        // before it has flown anywhere), resting on the floor under its
        // hull, with every part of the hull clear and where an air vehicle
        // may be.
        Medium::Air => {
            rules::landing_spot(parts.terrain, conn.pos.x, conn.pos.z).and_then(|spot| {
                let at_ground = Pose {
                    pos: spot,
                    yaw: conn.yaw,
                };
                let pose = Pose {
                    pos: Vec3f {
                        y: rules::hull_floor(parts.terrain, kind, at_ground),
                        ..spot
                    },
                    yaw: conn.yaw,
                };
                rules::air_pose_ok(parts.terrain, kind, pose).then_some((pose, spot))
            })
        }
        // A boat appears on the water its owner is in or beside
        // (`boat_berth`): afloat, in the owner's reach.
        Medium::Water => rules::boat_berth(parts.terrain, kind, conn.pos, conn.yaw),
    };
    let Some((pose, spot)) = pose else {
        let line = match kind.medium {
            Medium::Air => format!("There is no room for your {} here.", kind.name),
            Medium::Water if too_deep_to_launch(parts.terrain, kind, conn) => {
                "Come up to the surface first.".to_string()
            }
            Medium::Water => format!(
                "There is no water here to float your {}. Stand at the water's edge.",
                kind.name
            ),
        };
        handlers::send_refusal(&mut *parts.server, cid, &line);
        return;
    };
    let cell = aoi::cell_for(pose.pos.x, pose.pos.z);
    let mut vehicle = Vehicle {
        id: rules::mint_vehicle_id(),
        kind,
        owner: cid,
        deed: item.path.as_str(),
        pose,
        seats: vec![None; kind.seats.len()],
        set_down: spot,
        sequence: 0,
        driver_ack: 0,
        speed_now: 0.0,
        empty_since: None,
        cell,
        last_sent_at: None,
    };
    handlers::send_vehicle_spawn(
        &mut *parts.server,
        &viewers(parts.connections, parts.aoi, in_world, cell),
        &vehicle,
    );
    take_seat(
        &mut *parts.server,
        &mut *parts.connections,
        in_world,
        cid,
        &mut vehicle,
        HELM,
        now,
    );
    boarded.push(cid);
    tracing::info!(
        char_id = cid,
        vehicle = vehicle.id,
        kind = %kind.id,
        x = pose.pos.x,
        y = pose.pos.y,
        z = pose.pos.z,
        "vehicle summoned"
    );
    handlers::send_system_line(
        &mut *parts.server,
        cid,
        &match kind.medium {
            Medium::Air => format!(
                "You take the helm of your {}. Fly low and use the {} again (or /disembark) to land.",
                kind.name, item.name
            ),
            Medium::Water => format!(
                "You take the helm of your {}. Use the {} again to put it away, or /disembark to climb out.",
                kind.name, item.name
            ),
        },
    );
    parts.vehicles.insert(vehicle.id, vehicle);
}

/// The soak's way to put a vehicle of a kind no deed names under a player (a
/// long hull, a fast thin one): everything a deed's summon does, with the
/// kind given. Nothing for a player who already has a vehicle out.
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) fn summon_kind(
    parts: &mut VehicleParts<'_>,
    cid: ClientId,
    item: &'static crate::world::items::Item,
    kind: &'static VehicleKind,
    now: Instant,
    in_world: &[ClientId],
) {
    if parts.vehicles.values().any(|v| v.owner == cid) {
        return;
    }
    let mut boarded = Vec::new();
    summon(parts, cid, item, kind, now, in_world, &mut boarded);
    if !boarded.is_empty() {
        spawning::settle_takeoffs(
            &mut *parts.server,
            &mut *parts.connections,
            &mut *parts.enemies,
            in_world,
            boarded,
        );
    }
}

/// Whether a swimmer whose boat found no berth would have found one at the
/// surface over the same spot: a diver too deep for the hull to be in reach,
/// who is told to come up rather than to find water.
fn too_deep_to_launch(terrain: &Terrain, kind: &VehicleKind, conn: &PerConnection) -> bool {
    let Some(surface) = terrain.float_height(conn.pos.x, conn.pos.z) else {
        return false;
    };
    conn.swimming
        && conn.pos.y < surface - 0.01
        && rules::boat_berth(
            terrain,
            kind,
            Vec3f {
                y: surface,
                ..conn.pos
            },
            conn.yaw,
        )
        .is_some()
}

/// Whether the owner must land their air vehicle before their deed puts it
/// away (a boat needs no landing: its set-down is the water it floats on):
/// whenever it is theirs to fly, which is aboard it with the helm their own
/// or empty. (At the helm only, an owner alone would step to another seat in
/// the air and put it away from there: a way down from any height with no
/// landing. A review finding, 2026-12-15.) With someone else at the helm, or
/// from the ground, the deed works wherever the vehicle is: the owner's tool
/// against a stranger flying it.
fn owner_lands_first(owner_aboard: bool, helm: Option<ClientId>, owner: ClientId) -> bool {
    owner_aboard && helm.is_none_or(|at_helm| at_helm == owner)
}

/// The owner's deed used with its vehicle out: the vehicle goes back into
/// the deed. An owner whose vehicle is theirs to fly lands it first
/// (`owner_lands_first`; the landing rule, as for `Disembark`); otherwise the
/// deed puts it away from wherever it is, and everyone aboard is set down at
/// the vehicle's set-down spot.
fn put_away(
    parts: &mut VehicleParts<'_>,
    cid: ClientId,
    vid: EntityId,
    now: Instant,
    in_world: &[ClientId],
) {
    let (Some(conn), Some(vehicle)) = (parts.connections.get(&cid), parts.vehicles.get(&vid))
    else {
        return;
    };
    if conn
        .vehicle_changed_at
        .is_some_and(|t| now.saturating_duration_since(t) < VEHICLE_CHANGE_COOLDOWN)
    {
        handlers::send_refusal(&mut *parts.server, cid, WAIT);
        return;
    }
    let aboard_it = conn.aboard.is_some_and(|a| a.vehicle == vid);
    if vehicle.kind.medium == Medium::Air && owner_lands_first(aboard_it, vehicle.helm(), cid) {
        if let Some(why) = landing_refusal(parts.terrain, vehicle) {
            handlers::send_refusal(&mut *parts.server, cid, why);
            return;
        }
    }
    let name = vehicle.kind.name.clone();
    end_vehicle(parts, vid, Ending::PutAway, now, in_world);
    if let Some(conn) = parts.connections.get_mut(&cid) {
        conn.vehicle_changed_at = Some(now);
    }
    handlers::send_system_line(
        &mut *parts.server,
        cid,
        &format!("You put your {name} away."),
    );
}

/// Why nobody may get off `vehicle` where it is, if they may not: it is
/// more than `VEHICLE_LAND_HEIGHT` over the floor under its hull, or its
/// middle is not over a spot a body may be set down on.
fn landing_refusal(terrain: &Terrain, vehicle: &Vehicle) -> Option<&'static str> {
    if !(vehicle.height_over_floor(terrain) <= VEHICLE_LAND_HEIGHT) {
        Some(TOO_HIGH)
    } else if rules::landing_spot(terrain, vehicle.pose.pos.x, vehicle.pose.pos.z).is_none() {
        Some(NO_LANDING)
    } else {
        None
    }
}

/// Which seat a `Board` for `seat` gets aboard `vehicle`: the one asked for
/// when it exists and is free, or (`ANY_SEAT`) the server's pick: the helm
/// for the owner, a passenger seat for anyone else, the helm when that is
/// all that is left.
fn pick_seat(vehicle: &Vehicle, cid: ClientId, seat: u8) -> Result<u8, &'static str> {
    let free = |n: usize| vehicle.seats.get(n).is_some_and(Option::is_none);
    if seat == ANY_SEAT {
        let pick = if cid == vehicle.owner && free(HELM as usize) {
            Some(HELM as usize)
        } else {
            (1..vehicle.seats.len())
                .find(|&n| free(n))
                .or_else(|| free(HELM as usize).then_some(HELM as usize))
        };
        pick.map(|n| n as u8).ok_or("It is full.")
    } else if seat as usize >= vehicle.seats.len() {
        Err("There is no such seat.")
    } else if !free(seat as usize) {
        Err("That seat is taken.")
    } else {
        Ok(seat)
    }
}

/// `Board`: a seat taken from the ground, or another seat taken by someone
/// already aboard the same vehicle.
fn board(
    parts: &mut VehicleParts<'_>,
    cid: ClientId,
    vid: EntityId,
    seat: u8,
    now: Instant,
    in_world: &[ClientId],
    boarded: &mut Vec<ClientId>,
) {
    let hunted = is_hunted(parts.enemies, cid);
    let Some(conn) = parts.connections.get(&cid) else {
        return;
    };
    let refuse = |server: &mut RenetServer, why: &str| handlers::send_refusal(server, cid, why);
    if let Some(a) = conn.aboard {
        // Already aboard: a move to another seat of the same vehicle. Any
        // other id gets one answer, whether or not it names a vehicle.
        if a.vehicle != vid {
            refuse(&mut *parts.server, handlers::ABOARD_REFUSAL);
            return;
        }
        if seat == ANY_SEAT || seat == a.seat {
            refuse(&mut *parts.server, "You are already aboard.");
            return;
        }
        if conn
            .vehicle_changed_at
            .is_some_and(|t| now.saturating_duration_since(t) < VEHICLE_CHANGE_COOLDOWN)
        {
            refuse(&mut *parts.server, WAIT);
            return;
        }
        let Some(vehicle) = parts.vehicles.get_mut(&vid) else {
            // Aboard a vehicle that is gone: the next vehicle step sets the
            // body down (`step_vehicles`).
            return;
        };
        let to = match pick_seat(vehicle, cid, seat) {
            Ok(to) => to,
            Err(why) => {
                refuse(&mut *parts.server, why);
                return;
            }
        };
        if let Some(old) = vehicle.seats.get_mut(a.seat as usize) {
            *old = None;
        }
        take_seat(
            &mut *parts.server,
            &mut *parts.connections,
            in_world,
            cid,
            vehicle,
            to,
            now,
        );
        return;
    }
    // From the ground. What the body's own state refuses comes first: it
    // says nothing about the vehicle asked for.
    if let Some(why) = board_refusal(conn, hunted, now) {
        refuse(&mut *parts.server, why);
        return;
    }
    // No such vehicle (it ended, or the id was made up) and a vehicle out of
    // reach get ONE line, so a `Board` tells a player nothing about which
    // vehicle ids are out in the zone: the rule for inspect, skills and
    // casts (a target that is absent and one that is too far answer alike;
    // a review finding, 2026-12-15). In reach means within the kind's reach
    // of the hull along a path a body could walk: distance alone would let
    // a hand through a wall.
    let (at, terrain) = (conn.pos, parts.terrain);
    let Some(vehicle) = parts
        .vehicles
        .get_mut(&vid)
        .filter(|v| rules::in_boarding_reach(terrain, v.kind, v.pose, at))
    else {
        refuse(&mut *parts.server, NOTHING_IN_REACH);
        return;
    };
    let kind = vehicle.kind;
    // (Asked of a vehicle in reach only: the answer tells nothing of one
    // that is not.)
    if let Some(why) = water_refusal(conn, kind) {
        refuse(&mut *parts.server, why);
        return;
    }
    if !(vehicle.speed_now <= rules::VEHICLE_BOARD_MAX_SPEED) {
        refuse(&mut *parts.server, "It is moving too fast to board.");
        return;
    }
    let to = match pick_seat(vehicle, cid, seat) {
        Ok(to) => to,
        Err(why) => {
            refuse(&mut *parts.server, why);
            return;
        }
    };
    take_seat(
        &mut *parts.server,
        &mut *parts.connections,
        in_world,
        cid,
        vehicle,
        to,
        now,
    );
    boarded.push(cid);
    tracing::info!(char_id = cid, vehicle = vid, seat = to, "vehicle boarded");
    handlers::send_system_line(
        &mut *parts.server,
        cid,
        &if to == HELM {
            format!("You take the helm of the {}.", kind.name)
        } else {
            format!("You board the {}.", kind.name)
        },
    );
}

/// `Disembark`. From an air vehicle: let only where the vehicle is low over
/// a spot a body may be set down on, and then the body is put on that spot:
/// no drop a body could steer onto a top. A vehicle left by its driver comes
/// to rest on its floor. From a boat: always let, into the water under the
/// boat's middle (or, where a body cannot be put there, at the boat's
/// set-down spot, the last water its middle was over where one could).
fn disembark(parts: &mut VehicleParts<'_>, cid: ClientId, now: Instant) {
    let Some(conn) = parts.connections.get_mut(&cid) else {
        return;
    };
    let Some(a) = conn.aboard else {
        handlers::send_refusal(&mut *parts.server, cid, "You are not aboard anything.");
        return;
    };
    let Some(vehicle) = parts.vehicles.get_mut(&a.vehicle) else {
        // Aboard a vehicle that is gone: the next vehicle step sets the body
        // down (`step_vehicles`).
        return;
    };
    if conn
        .vehicle_changed_at
        .is_some_and(|t| now.saturating_duration_since(t) < VEHICLE_CHANGE_COOLDOWN)
    {
        handlers::send_refusal(&mut *parts.server, cid, WAIT);
        return;
    }
    let spot = match vehicle.kind.medium {
        Medium::Air => {
            if let Some(why) = landing_refusal(parts.terrain, vehicle) {
                handlers::send_refusal(&mut *parts.server, cid, why);
                return;
            }
            let Some(spot) =
                rules::landing_spot(parts.terrain, vehicle.pose.pos.x, vehicle.pose.pos.z)
            else {
                return;
            };
            spot
        }
        // Under the boat or not at all: the last spot that answered may be
        // far back along the way it came. (A boat lies only where a swimmer
        // could be, so there is room under it; this is a guard.)
        Medium::Water => {
            let Some(spot) =
                rules::water_spot(parts.terrain, vehicle.pose.pos.x, vehicle.pose.pos.z)
            else {
                handlers::send_refusal(&mut *parts.server, cid, NO_ROOM_TO_CLIMB_OUT);
                return;
            };
            spot
        }
    };
    set_down(&mut *parts.server, cid, conn, spot);
    conn.vehicle_changed_at = Some(now);
    if let Some(slot) = vehicle.seats.get_mut(a.seat as usize) {
        *slot = None;
    }
    if vehicle.is_empty() {
        vehicle.empty_since = Some(now);
    }
    if a.seat == HELM && vehicle.kind.medium == Medium::Air {
        // Nobody flies it now: it settles onto the floor under it, when the
        // hull fits there (else it hangs where it was left). (A boat left by
        // its driver lies where it is.)
        let rest = Pose {
            pos: Vec3f {
                y: rules::hull_floor(parts.terrain, vehicle.kind, vehicle.pose),
                ..vehicle.pose.pos
            },
            ..vehicle.pose
        };
        if rules::air_pose_ok(parts.terrain, vehicle.kind, rest) {
            vehicle.pose = rest;
            vehicle.sequence = vehicle.sequence.wrapping_add(1);
        }
    }
    if a.seat == HELM {
        vehicle.speed_now = 0.0;
    }
    tracing::info!(char_id = cid, vehicle = vehicle.id, "vehicle left");
    handlers::send_system_line(
        &mut *parts.server,
        cid,
        match vehicle.kind.medium {
            Medium::Air => "You step down.",
            Medium::Water => "You climb out into the water.",
        },
    );
}

/// End a vehicle: everyone aboard is set down at its set-down spot (asked
/// again as it is used), the players who could see it are told it is gone,
/// and it leaves the world. An owner whose deed went while they rode in the
/// air pays what a fall from the vehicle's height costs (nothing over water
/// deep enough to catch one): they had it under them and let it go. Nobody
/// else pays: a passenger lost nothing and could have ridden down, and a
/// boat is no height over anything.
fn end_vehicle(
    parts: &mut VehicleParts<'_>,
    vid: EntityId,
    why: Ending,
    now: Instant,
    in_world: &[ClientId],
) {
    let Some(vehicle) = parts.vehicles.remove(&vid) else {
        return;
    };
    let terrain = parts.terrain;
    let spot = checked_set_down(terrain, Some(vehicle.kind.medium), vehicle.set_down);
    let name = &vehicle.kind.name;
    let middle = vehicle.pose.pos;
    let in_the_air = vehicle.kind.medium == Medium::Air;
    let height = if in_the_air {
        vehicle.height_over_floor(terrain).max(0.0)
    } else {
        0.0
    };
    let cushioned = terrain
        .water_level(middle.x, middle.z)
        .is_some_and(|level| {
            level - terrain.ground(middle.x, middle.z) >= crate::world::water::CUSHION_DEPTH
        });
    for cid in vehicle.occupants() {
        let Some(conn) = parts.connections.get_mut(&cid) else {
            continue;
        };
        if conn.aboard.is_none_or(|a| a.vehicle != vid) {
            continue;
        }
        set_down(&mut *parts.server, cid, conn, spot);
        conn.vehicle_changed_at = Some(now);
        let line = match (why, cid == vehicle.owner) {
            (Ending::PutAway, true) | (Ending::Idle, _) => None,
            (Ending::PutAway, false) => {
                Some(format!("The {name} is put away, and you are set down."))
            }
            (Ending::DeedLost, true) if in_the_air => {
                Some(format!("Your {name} is gone, and you fall!"))
            }
            (Ending::DeedLost, true) => Some(format!("Your {name} is gone.")),
            (Ending::DeedLost, false) => Some(format!("The {name} is gone, and you are set down.")),
            (Ending::OwnerGone, _) => Some(format!(
                "The {name}'s owner has left, and you are set down."
            )),
        };
        if let Some(line) = line {
            handlers::send_system_line(&mut *parts.server, cid, &line);
        }
        if why == Ending::DeedLost && cid == vehicle.owner && in_the_air {
            movement::land(
                &mut *parts.server,
                cid,
                conn,
                fall::Landing {
                    impact_speed: 0.0,
                    drop: height,
                    harmless: cushioned,
                },
                now,
            );
        }
    }
    // The owner, when they were not aboard to be told above.
    if let Some(owner) = parts
        .connections
        .get(&vehicle.owner)
        .filter(|c| c.in_world && !vehicle.occupants().any(|cid| cid == vehicle.owner))
    {
        let line = match why {
            Ending::DeedLost if owner.hp > 0.0 => Some(format!("Your {name} is gone.")),
            Ending::Idle if vehicle.kind.park_secs > 0 => {
                Some(format!("Your {name} has gone back where it came from."))
            }
            _ => None,
        };
        if let Some(line) = line {
            handlers::send_system_line(&mut *parts.server, vehicle.owner, &line);
        }
    }
    for viewer in viewers(parts.connections, parts.aoi, in_world, vehicle.cell) {
        handlers::send_entity_despawn(&mut *parts.server, viewer, vid);
    }
    tracing::info!(
        vehicle = vid,
        owner = vehicle.owner,
        kind = %vehicle.kind.id,
        ?why,
        height,
        "vehicle ended"
    );
}

pub(in crate::world) fn step_vehicles(
    parts: &mut VehicleParts<'_>,
    now: Instant,
    dt: f32,
    in_world: &[ClientId],
) {
    // 1. Seats and bodies agree. A seat whose body has gone (a port, a
    //    death, a logout: each takes the body off on its own side) is free
    //    again; a body aboard a vehicle that is gone, or in a seat that is
    //    not its own, is set down where it was last told it would be.
    for vehicle in parts.vehicles.values_mut() {
        let id = vehicle.id;
        for (n, seat) in vehicle.seats.iter_mut().enumerate() {
            let holds = seat.is_some_and(|cid| {
                parts.connections.get(&cid).is_some_and(|c| {
                    c.aboard
                        .is_some_and(|a| a.vehicle == id && a.seat as usize == n)
                })
            });
            if !holds {
                *seat = None;
            }
        }
        if !vehicle.is_empty() {
            vehicle.empty_since = None;
        } else if vehicle.empty_since.is_none() {
            vehicle.empty_since = Some(now);
        }
    }
    for (cid, conn) in parts.connections.iter_mut() {
        let Some(a) = conn.aboard else {
            continue;
        };
        let seated = parts
            .vehicles
            .get(&a.vehicle)
            .is_some_and(|v| v.seats.get(a.seat as usize) == Some(&Some(*cid)));
        if !seated {
            tracing::error!(
                char_id = conn.char_id,
                vehicle = a.vehicle,
                seat = a.seat,
                "aboard a vehicle that does not hold them; set down"
            );
            let spot = checked_set_down(parts.terrain, None, a.set_down);
            set_down(&mut *parts.server, *cid, conn, spot);
        }
    }
    // 2. A vehicle is its owner's deed: with the owner out of the world or
    //    the deed out of their holdings it ends, whether or not the owner is
    //    aboard; and so does one that stood empty for its kind's park time.
    let ending: Vec<(EntityId, Ending)> = parts
        .vehicles
        .values()
        .filter_map(|v| {
            let why = match parts.connections.get(&v.owner) {
                None => Ending::OwnerGone,
                Some(owner) if !owner.inventory.holds(v.deed) => Ending::DeedLost,
                Some(_) => {
                    let parked = std::time::Duration::from_secs(u64::from(v.kind.park_secs));
                    v.empty_since
                        .filter(|t| now.saturating_duration_since(*t) >= parked)
                        .map(|_| Ending::Idle)?
                }
            };
            Some((v.id, why))
        })
        .collect();
    for (vid, why) in ending {
        end_vehicle(parts, vid, why, now, in_world);
    }
    // 3. Each driven vehicle takes its step: the helm's Move steers (its
    //    direction and its facing), unless it is stale or the driver's link
    //    is down, when an air vehicle holds and a boat is carried by the
    //    current alone. A vehicle with nobody at the helm does not step at
    //    all: an empty boat lies where it was left.
    for vehicle in parts.vehicles.values_mut() {
        let Some(driver) = vehicle.helm().and_then(|cid| parts.connections.get(&cid)) else {
            vehicle.speed_now = 0.0;
            // Nobody's Move is in this pose (the wire's word for it: 0).
            vehicle.driver_ack = 0;
            continue;
        };
        let fresh = driver.linkdead_since.is_none()
            && driver
                .last_move_received
                .is_some_and(|t| now.saturating_duration_since(t) < STALE_MOVE_THRESHOLD);
        let (dir, want_yaw) = if fresh {
            (driver.latest_direction, driver.yaw)
        } else {
            (Vec3f::ZERO, vehicle.pose.yaw)
        };
        let before = vehicle.pose;
        vehicle.pose = rules::step(parts.terrain, vehicle.kind, before, dir, want_yaw, dt);
        vehicle.sequence = vehicle.sequence.wrapping_add(1);
        vehicle.driver_ack = driver.last_move_seq;
        vehicle.speed_now = if dt > 0.0 {
            before.pos.distance_to(vehicle.pose.pos) / dt
        } else {
            0.0
        };
        // The set-down spot follows the vehicle over ground (under a boat,
        // water) a body may be put on, and stays where it was over anything
        // else.
        if let Some(spot) = rules::set_down_spot(
            parts.terrain,
            vehicle.kind.medium,
            vehicle.pose.pos.x,
            vehicle.pose.pos.z,
        ) {
            vehicle.set_down = spot;
        }
        // A vehicle that crossed into another AOI cell comes into view of
        // some players and leaves the view of others. (Everyone aboard
        // crosses in the movement step, filed under the vehicle's position:
        // their spawns follow this one on the ordered channel.)
        let cell = aoi::cell_for(vehicle.pose.pos.x, vehicle.pose.pos.z);
        if cell != vehicle.cell {
            for cid in in_world {
                let Some(viewer) = parts.connections.get(cid) else {
                    continue;
                };
                let saw = parts.aoi.can_see(viewer.aoi_cell, vehicle.cell);
                let sees = parts.aoi.can_see(viewer.aoi_cell, cell);
                if sees && !saw {
                    handlers::send_vehicle_spawn(
                        &mut *parts.server,
                        std::slice::from_ref(cid),
                        vehicle,
                    );
                } else if saw && !sees {
                    handlers::send_entity_despawn(&mut *parts.server, *cid, vehicle.id);
                }
            }
            vehicle.cell = cell;
        }
    }
    // 4. Everyone aboard is where their seat is, and knows where they would
    //    be set down.
    for vehicle in parts.vehicles.values() {
        for (n, seat) in vehicle.seats.iter().enumerate() {
            let (Some(cid), Some(place)) = (seat, vehicle.kind.seats.get(n)) else {
                continue;
            };
            let Some(conn) = parts.connections.get_mut(cid) else {
                continue;
            };
            if let Some(a) = conn
                .aboard
                .as_mut()
                .filter(|a| a.vehicle == vehicle.id && a.seat as usize == n)
            {
                a.vehicle_pos = vehicle.pose.pos;
                a.set_down = vehicle.set_down;
                conn.pos = vehicle.pose.seat(place);
                conn.vertical = fall::Vertical::default();
            }
        }
    }
}

pub(in crate::world) fn relay_vehicles(
    parts: &mut VehicleParts<'_>,
    now: Instant,
    in_world: &[ClientId],
) {
    // Whoever's seat changed since they and the players in view were last
    // told is told now (taking one, leaving one, moving to another).
    for cid in in_world {
        let Some(conn) = parts.connections.get_mut(cid) else {
            continue;
        };
        let aboard = conn.aboard.map(|a| (a.vehicle, a.seat));
        if aboard == conn.aboard_told {
            continue;
        }
        conn.aboard_told = aboard;
        let (id, cell) = (conn.char_id as u64, conn.aoi_cell);
        let visible = parts.aoi.entities_visible_from(cell);
        let recipients: Vec<ClientId> = in_world
            .iter()
            .filter(|peer| *peer == cid || visible.contains(*peer))
            .copied()
            .collect();
        handlers::send_player_aboard(
            &mut *parts.server,
            &recipients,
            id,
            aboard.map(|a| a.0),
            aboard.map_or(0, |a| a.1),
        );
    }
    // Where each vehicle is, to the players who can see it: every tick while
    // someone is at the helm, a keepalive while it is parked.
    for vehicle in parts.vehicles.values_mut() {
        let due = vehicle.helm().is_some()
            || vehicle
                .last_sent_at
                .is_none_or(|t| now.saturating_duration_since(t) >= rules::VEHICLE_KEEPALIVE);
        if !due {
            continue;
        }
        let recipients = viewers(parts.connections, parts.aoi, in_world, vehicle.cell);
        if recipients.is_empty() {
            continue;
        }
        vehicle.last_sent_at = Some(now);
        handlers::send_vehicle_position(&mut *parts.server, &recipients, vehicle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::connection::Flight;

    fn conn_at(now: Instant) -> PerConnection {
        PerConnection::from_spawn(crate::world::connection::tests::test_spawn(), now)
    }

    fn seated(conn: &mut PerConnection) {
        conn.aboard = Some(Aboard {
            vehicle: protocol::world::VEHICLE_ID_BASE,
            seat: 1,
            vehicle_pos: conn.pos,
            set_down: conn.pos,
        });
    }

    /// The boarding rule, in order: dead, flying, a fight, falling, held,
    /// too soon; and from the water, a boat alone.
    #[test]
    fn a_seat_is_refused_in_a_fight_and_taken_after_it() {
        let now = Instant::now();
        let mut conn = conn_at(now);
        assert_eq!(board_refusal(&conn, false, now), None);
        assert_eq!(
            board_refusal(&conn, true, now),
            Some(IN_COMBAT),
            "a mob hunts them"
        );
        conn.last_damaged_at = Some(now);
        assert_eq!(board_refusal(&conn, false, now), Some(IN_COMBAT));
        let later = now + VEHICLE_COMBAT_LOCKOUT;
        assert_eq!(
            board_refusal(&conn, false, later),
            None,
            "the fight is over"
        );
        conn.last_attack_at = Some(later);
        assert_eq!(
            board_refusal(&conn, false, later),
            Some(IN_COMBAT),
            "a swing dealt counts"
        );
        conn.last_attack_at = None;
        conn.last_hostile_cast_at = Some(later);
        assert_eq!(
            board_refusal(&conn, false, later),
            Some(IN_COMBAT),
            "a hostile spell cast counts, on a player struck from range too"
        );
        conn.last_hostile_cast_at = None;
        conn.swimming = true;
        assert_eq!(
            board_refusal(&conn, false, later),
            None,
            "a swimmer is refused by the kind, not by the rule for everyone"
        );
        let kind = |id: &str| rules::kind(id).expect("a shipped kind");
        assert_eq!(
            water_refusal(&conn, kind("griffon")),
            Some(FROM_WATER),
            "nothing that flies is boarded from the water"
        );
        assert_eq!(water_refusal(&conn, kind("rowboat")), None, "a boat is");
        conn.swimming = false;
        assert_eq!(water_refusal(&conn, kind("griffon")), None);
        conn.vertical = fall::harmless_drop(10.0);
        assert!(
            board_refusal(&conn, false, later).is_some(),
            "no seat mid-fall"
        );
        conn.vertical = fall::Vertical::default();
        conn.flight = Some(Flight {
            speed: 20.0,
            ground_y: 0.0,
        });
        assert_eq!(
            board_refusal(&conn, false, later),
            Some(handlers::FLYING_REFUSAL)
        );
        conn.flight = None;
        conn.vehicle_changed_at = Some(later);
        assert_eq!(board_refusal(&conn, false, later), Some(WAIT));
        conn.hp = 0.0;
        assert_eq!(
            board_refusal(&conn, false, later),
            Some("You cannot do that while dead.")
        );
    }

    /// Nothing touches anyone aboard a vehicle or in a GM's flight, and they
    /// touch nothing, whatever their PvP flags; their pets stay fair game,
    /// and fight nobody's.
    #[test]
    fn nobody_fights_to_or_from_a_seat_or_the_air() {
        let now = Instant::now();
        let mut a = conn_at(now);
        let mut b = conn_at(now);
        a.pvp_override_on = true;
        b.pvp_override_on = true;
        assert!(crate::world::combat::can_attack(&a, &b, None, None));
        assert!(!a.untouchable());
        seated(&mut a);
        assert!(
            a.untouchable(),
            "a passenger is not flying, and is untouchable"
        );
        assert!(!a.is_flying());
        assert!(!crate::world::combat::can_attack(&a, &b, None, None));
        assert!(!crate::world::combat::can_attack(&b, &a, None, None));
        assert!(crate::world::combat::can_attack_pet_of(&b, &a));
        assert!(!crate::world::combat::can_attack_pet_of(&a, &b));
        a.aboard = None;
        a.flight = Some(Flight {
            speed: 20.0,
            ground_y: 0.0,
        });
        assert!(a.untouchable());
        assert!(!crate::world::combat::can_attack(&a, &b, None, None));
        assert!(!crate::world::combat::can_attack(&b, &a, None, None));
    }

    /// A kill credited to someone aboard a vehicle pays nothing (their pet's
    /// work, done for an owner no mob could answer); the same credit on foot
    /// pays, and so does a credit to nobody the server knows (a mob's kill).
    #[test]
    fn a_kill_credited_to_someone_aboard_pays_nothing() {
        let now = Instant::now();
        let mut connections: HashMap<ClientId, PerConnection> = HashMap::new();
        connections.insert(7, conn_at(now));
        assert!(kill_pays(&connections, Some(7)));
        assert!(kill_pays(&connections, None));
        assert!(kill_pays(
            &connections,
            Some(protocol::world::ENEMY_ID_BASE + 3)
        ));
        if let Some(c) = connections.get_mut(&7) {
            seated(c);
        }
        assert!(!kill_pays(&connections, Some(7)));
    }

    /// Aboard, a body is saved at the vehicle's set-down spot, never in its
    /// seat; any server move of the body takes it off the vehicle; and a
    /// seat is a seat to every watcher and to `/camp`.
    #[test]
    fn a_body_aboard_is_saved_on_the_ground_and_a_port_takes_it_off() {
        let now = Instant::now();
        let mut conn = conn_at(now);
        let spot = Vec3f {
            x: 40.0,
            y: 2.0,
            z: -15.0,
        };
        conn.aboard = Some(Aboard {
            vehicle: protocol::world::VEHICLE_ID_BASE,
            seat: 0,
            vehicle_pos: Vec3f {
                x: 300.0,
                y: 90.0,
                z: 300.0,
            },
            set_down: spot,
        });
        conn.pos = Vec3f {
            x: 300.0,
            y: 90.5,
            z: 299.0,
        };
        let saved = conn.saved_pos();
        assert_eq!((saved.x, saved.y, saved.z), (spot.x, spot.y, spot.z));
        assert_eq!(conn.aoi_pos().x, 300.0, "filed under the vehicle");
        assert!(conn.at_helm() && conn.seated_for_camp());
        assert_eq!(conn.pose(), protocol::world::Pose::Sitting);
        conn.latest_direction = Vec3f {
            x: 0.0,
            y: 1.0,
            z: -1.0,
        };
        conn.teleport_to(Vec3f::ZERO);
        assert!(conn.aboard.is_none(), "a port left them in their seat");
        assert!(!conn.untouchable() && !conn.seated_for_camp());
        assert_eq!(conn.latest_direction.y, 0.0, "a driver's climb is no walk");
        let saved = conn.saved_pos();
        assert_eq!((saved.x, saved.y, saved.z), (0.0, 0.0, 0.0));
    }

    /// An owner lands what is theirs to fly before their deed puts it away:
    /// at the helm, and aboard with nobody at the helm (a step to another
    /// seat in the air is no way round the landing). With someone else at
    /// the helm, or from the ground, the deed works wherever the vehicle is.
    #[test]
    fn an_owner_lands_what_is_theirs_to_fly() {
        let (owner, other): (ClientId, ClientId) = (7, 9);
        assert!(owner_lands_first(true, Some(owner), owner), "at the helm");
        assert!(
            owner_lands_first(true, None, owner),
            "aboard, with nobody at the helm"
        );
        assert!(
            !owner_lands_first(true, Some(other), owner),
            "a stranger flies it: the deed is the owner's way out"
        );
        assert!(!owner_lands_first(false, Some(other), owner));
        assert!(!owner_lands_first(false, None, owner), "from the ground");
    }

    /// A helm that steers is not sitting still (no camp from it); a helm that
    /// holds is, and so is any passenger, whatever its Moves say.
    #[test]
    fn a_helm_that_steers_is_not_sitting_still() {
        let now = Instant::now();
        let ahead = Vec3f {
            x: 0.0,
            y: 0.0,
            z: 1.0,
        };
        let mut conn = conn_at(now);
        seated(&mut conn);
        conn.latest_direction = ahead;
        assert!(!conn.steering(), "a passenger steers nothing");
        if let Some(a) = conn.aboard.as_mut() {
            a.seat = HELM;
        }
        assert!(conn.steering());
        conn.latest_direction = Vec3f {
            x: 0.0,
            y: -1.0,
            z: 0.0,
        };
        assert!(conn.steering(), "a descent is steering");
        conn.latest_direction = Vec3f::ZERO;
        assert!(!conn.steering(), "a helm that holds");
        assert!(conn.seated_for_camp());
        conn.aboard = None;
        conn.latest_direction = ahead;
        assert!(!conn.steering(), "on foot");
    }

    /// The seat a `Board` gets: the owner the helm and anyone else a
    /// passenger seat when none is named, the helm when it is all that is
    /// left, and a named seat only when it exists and is free.
    #[test]
    fn the_owner_is_given_the_helm_and_anyone_else_a_passenger_seat() {
        let (owner, other, third): (ClientId, ClientId, ClientId) = (7, 9, 11);
        let kind = rules::kind("gyrocopter").expect("the gyrocopter is in the table");
        let mut v = Vehicle {
            id: protocol::world::VEHICLE_ID_BASE,
            kind,
            owner,
            deed: "res://data/loot/items/gyrocopter_key.tres",
            pose: Pose {
                pos: Vec3f::ZERO,
                yaw: 0.0,
            },
            seats: vec![None; kind.seats.len()],
            set_down: Vec3f::ZERO,
            sequence: 0,
            driver_ack: 0,
            speed_now: 0.0,
            empty_since: None,
            cell: aoi::cell_for(0.0, 0.0),
            last_sent_at: None,
        };
        assert_eq!(v.seats.len(), 2, "the test reads a two-seat kind");
        assert_eq!(pick_seat(&v, owner, ANY_SEAT), Ok(HELM));
        assert_eq!(pick_seat(&v, other, ANY_SEAT), Ok(1));
        assert_eq!(
            pick_seat(&v, other, HELM),
            Ok(HELM),
            "the helm is a seat like any other when it is asked for"
        );
        assert_eq!(pick_seat(&v, other, 2), Err("There is no such seat."));
        v.seats[1] = Some(other);
        assert_eq!(pick_seat(&v, third, 1), Err("That seat is taken."));
        assert_eq!(
            pick_seat(&v, third, ANY_SEAT),
            Ok(HELM),
            "the helm when it is all that is left"
        );
        v.seats[0] = Some(owner);
        assert_eq!(pick_seat(&v, third, ANY_SEAT), Err("It is full."));
    }
}
