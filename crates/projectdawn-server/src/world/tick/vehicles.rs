//! Vehicles in the world (the client repo's docs/design/vehicles.md, slices
//! 1a to 1c: seats, in the air and on the water, and decks to walk on). Three
//! steps of the tick:
//!
//! - `apply_requests` (step 4hh-vehicle, after the consumables, where a
//!   deed's use is queued): a deed summons its vehicle or puts it away, a
//!   player goes aboard, changes place aboard or leaves;
//! - `run_vehicles` (step 4z, just before the movement step): the places
//!   aboard and the bodies in them are made to agree, a vehicle whose owner or
//!   deed is gone or that stood empty too long ends, each driven vehicle takes
//!   its step (`world/vehicles.rs`, `step`), everyone on a deck takes theirs
//!   on it (`world/decks.rs`), and everyone aboard is put where the vehicle
//!   now has them;
//! - `fan_out_vehicles` (step 5m, after the pose relay): who is aboard what
//!   is told when it changes, and each vehicle's position is fanned, and that
//!   of everyone on a deck.
//!
//! What keeps it honest (the design's sections 3.7 and 5):
//!
//! - Nobody goes aboard in a fight, from the air, while held, from out of
//!   reach or through a wall (nor from the water, except aboard a boat), and
//!   going aboard settles the world round them as a takeoff does (every mob
//!   forgets them, what they left ticking ends, their pet stands down).
//! - A deck is walked in the vehicle's own frame, at the walker's own speed,
//!   and never off its edge: a step on it is no step in the world.
//! - Nobody leaves a vehicle to wherever they happen to be aboard it. A body
//!   is set down only on a spot its vehicle's medium answered for
//!   (`set_down_spot`: bare ground a foot reaches under an air vehicle, water
//!   a swimmer reaches under a boat): at the foot of a gangway or under the
//!   vehicle when it is over one (`Disembark`; an air vehicle low over it),
//!   else the vehicle's set-down spot, the last such spot its middle passed
//!   over. `Obstacles::place` is never used for it.
//! - Every server move of a body takes it off its vehicle first
//!   (`PerConnection::teleport_to`), a death sets it down before the corpse
//!   is made (`set_down_the_dying`), and a save writes where it would be set
//!   down: the ground an air vehicle has landed on, else its set-down spot
//!   (`landed_on`).
//! - A vehicle is its owner's deed: with the deed out of the owner's
//!   holdings, or the owner out of the world, it ends, and everyone aboard
//!   is set down. One vehicle a player.

use super::*;
use crate::world::connection::{Aboard, Place};
use crate::world::decks::{Deck, OnDeck};
use crate::world::obstacles::P2;
use crate::world::terrain::Terrain;
use crate::world::vehicles::{self as rules, Medium, Pose, Vehicle, VehicleKind, HELM};
use crate::world::{fall, VEHICLE_CHANGE_COOLDOWN, VEHICLE_COMBAT_LOCKOUT, VEHICLE_PLACE_COOLDOWN};
use protocol::world::{ANY_SEAT, ON_DECK};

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
const FULL: &str = "It is full.";
const NO_SUCH_SEAT: &str = "There is no such seat.";
const SEAT_TAKEN: &str = "That seat is taken.";
/// The refusals of a vehicle with a deck: its seats are walked to.
pub(crate) const COME_ABOARD_FIRST: &str = "Come aboard first.";
pub(crate) const SEAT_TOO_FAR: &str = "That seat is too far away.";
pub(crate) const NO_SEAT_NEAR: &str = "There is no free seat beside you.";
/// The players who can see someone on a deck are told where they are again
/// once they have moved this far on it, m, or turned this far, rad (and at
/// `VEHICLE_KEEPALIVE`, since a position may be lost).
const DECK_MOVED: f32 = 0.005;
const DECK_TURNED: f32 = 0.001;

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
        let hated = e.threat.get(&id).is_some_and(|hate| *hate > 0.0);
        e.is_alive() && e.owner.is_none() && (e.target == Some(id) || hated)
    })
}

/// Why this player may not take a seat (or summon a vehicle) now, whatever
/// the vehicle, if they may not: dead, flying, in a fight (a blow dealt or
/// taken, or a hostile spell cast, inside `VEHICLE_COMBAT_LOCKOUT`, a blow at a
/// player through a pet, a song or a DoT among them, or a mob that hunts them,
/// `hunted`; a fall and drowning are no blow), falling,
/// unable to move, or inside the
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
        || recent(conn.last_struck_at, VEHICLE_COMBAT_LOCKOUT)
        || recent(conn.last_attack_at, VEHICLE_COMBAT_LOCKOUT)
        || recent(conn.last_hostile_cast_at, VEHICLE_COMBAT_LOCKOUT)
        || recent(conn.struck_a_player_at, VEHICLE_COMBAT_LOCKOUT)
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
/// and the water do not change, and a spot is in no doorway (doors are the
/// one thing among the solids that moves: `rules::landing_spot`), so a spot
/// that answered once answers again, and this is a guard against a bug, not
/// a path a player can take.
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

/// A body that is dying aboard a vehicle is set down first, where its vehicle
/// would leave it (`Aboard::set_down`): the corpse lies where the body is, and
/// under an airship that could be a crag's top or the mountains past the
/// zone's edge (the design's section 3.7). The death sweep calls it before it
/// reads where anyone died.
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

/// Put `cid` at `place` aboard `vehicle` (a seat that is free, a spot on its
/// deck), out of whatever place it had aboard: the body goes where that is,
/// and stops whatever it was doing.
fn take_place(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    in_world: &[ClientId],
    cid: ClientId,
    vehicle: &mut Vehicle,
    place: Place,
    now: Instant,
) {
    let Some(conn) = connections.get_mut(&cid) else {
        return;
    };
    let at = match place {
        Place::Seat(n) => match vehicle.kind.seats.get(n as usize) {
            Some(seat) => vehicle.pose.seat(seat),
            None => return,
        },
        Place::Deck(body) => vehicle.pose.place(body.pos),
    };
    vehicle.leave(cid);
    match place {
        Place::Seat(n) => {
            if let Some(slot) = vehicle.seats.get_mut(n as usize) {
                *slot = Some(cid);
            }
        }
        Place::Deck(_) => vehicle.walkers.push(cid),
    }
    vehicle.empty_since = None;
    conn.aboard = Some(Aboard {
        vehicle: vehicle.id,
        place,
        vehicle_pos: vehicle.pose.pos,
        set_down: vehicle.set_down,
    });
    conn.pos = at;
    conn.vertical = fall::Vertical::default();
    conn.is_sitting = false;
    conn.swimming = false;
    conn.jump_wanted = false;
    // What the body was walking toward is no steer and no step on a deck: the
    // next Move made for the new place is (the handler reads its `frame`).
    conn.latest_direction = Vec3f::ZERO;
    conn.last_attacked_enemy = None;
    conn.last_attacked_at = None;
    conn.vehicle_changed_at = Some(now);
    // A spell being cast ends where its caster goes aboard. Nothing is cast
    // from a seat or a deck; a bar begun on the ground ran on in one all the
    // same, where no blow reaches its caster to break it, and was let go the
    // moment they stepped off (the review of 2026-12-22). Nothing was taken
    // for it (a cast pays at its release). Stamped as an interrupt is, so a
    // release of this bar is refused whenever it comes; the caster and
    // everyone who drew the bar are told it is over.
    if !conn.cast_spell_name.is_empty() || conn.cast_set_at.is_some() {
        conn.cast_spell_name.clear();
        conn.cast_total_duration = 0.0;
        conn.cast_set_at = None;
        conn.cast_interrupted_at = Some(now);
        let caster = conn.char_id as u64;
        handlers::fan_out_cast_fail(
            server,
            in_world,
            caster,
            handlers::ABOARD_REFUSAL.to_string(),
        );
        handlers::fan_out_mana_update(server, &[cid], caster, conn.mp, conn.max_mp);
    }
    // Going aboard is a move: it ends a hide or a feign death.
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
    // One request a player a tick, the first they sent. An honest client asks
    // once a click. Unlimited, a client that packed a thousand deeds into one
    // tick had a thousand places looked for in it, and every refusal sent.
    let mut asked: Vec<ClientId> = Vec::new();
    for request in requests {
        let by = match &request {
            VehicleRequest::UseDeed { cid, .. }
            | VehicleRequest::Board { cid, .. }
            | VehicleRequest::Disembark { cid } => *cid,
        };
        if asked.contains(&by) {
            continue;
        }
        asked.push(by);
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
    // Going aboard settles the world round the boarder as a takeoff does:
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
    // (A deed that has just found no place waits before another is looked
    // for: the search below is the dearest thing a request costs, and a
    // client could otherwise ask for one every tick.)
    let refusal = refusal.or_else(|| {
        conn.summon_refused_at
            .is_some_and(|t| now.saturating_duration_since(t) < VEHICLE_PLACE_COOLDOWN)
            .then_some(WAIT)
    });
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
        if let Some(conn) = parts.connections.get_mut(&cid) {
            conn.summon_refused_at = Some(now);
        }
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
        walkers: Vec::new(),
        set_down: spot,
        sequence: 0,
        driver_ack: 0,
        speed_now: 0.0,
        flown: true,
        empty_since: None,
        cell,
        last_sent_at: None,
    };
    handlers::send_vehicle_spawn(
        &mut *parts.server,
        &viewers(parts.connections, parts.aoi, in_world, cell),
        &vehicle,
    );
    take_place(
        &mut *parts.server,
        &mut *parts.connections,
        in_world,
        cid,
        &mut vehicle,
        Place::Seat(HELM),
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
/// deed puts it away from wherever it is. Where everyone aboard is set down is
/// `end_vehicle`'s to say.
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
        if let Err(why) = landing(parts.terrain, vehicle) {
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

/// Whether an air vehicle is low enough over the floor under its hull for
/// anyone to get off it.
fn is_low(terrain: &Terrain, vehicle: &Vehicle) -> bool {
    rules::low_enough(vehicle.height_over_floor(terrain))
}

/// Where everyone aboard an air vehicle is set down when it goes from where it
/// is (`rules::under_the_hull`), or why its owner may not land it and put it
/// away there: it is more than `VEHICLE_LAND_HEIGHT` over the floor under its
/// hull, or over nowhere a body may be set down.
fn landing(terrain: &Terrain, vehicle: &Vehicle) -> Result<Vec3f, &'static str> {
    if !is_low(terrain, vehicle) {
        return Err(TOO_HIGH);
    }
    rules::under_the_hull(terrain, vehicle.kind, vehicle.pose).ok_or(NO_LANDING)
}

/// The ground an air vehicle that is low has landed on, for everyone aboard it
/// who leaves by no doing of their own: it ends, they die, they are saved
/// there and never seen again. `None` for one that is up in the air or over
/// nowhere a body may be set down, and for a boat: those leave them at their
/// set-down spot.
fn landed_on(terrain: &Terrain, vehicle: &Vehicle) -> Option<Vec3f> {
    if vehicle.kind.medium != Medium::Air {
        return None;
    }
    landing(terrain, vehicle).ok()
}

/// Which seat a `Board` for `seat` gets aboard a `vehicle` that has no deck:
/// the one asked for when it exists and is free, or (`ANY_SEAT`) the server's
/// pick: the helm for the owner, a passenger seat for anyone else, the helm
/// when that is all that is left.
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
        pick.map(|n| n as u8).ok_or(FULL)
    } else if seat as usize >= vehicle.seats.len() {
        Err(NO_SUCH_SEAT)
    } else if !free(seat as usize) {
        Err(SEAT_TAKEN)
    } else {
        Ok(seat)
    }
}

/// Where a `Board` for `seat` puts a body that stands beside `vehicle`, at
/// `at` and facing `yaw` in the world. Without a deck, in a seat
/// (`pick_seat`). With one, up the nearest gangway onto the deck, still
/// facing the way it faced; its owner straight to the helm when that is free;
/// and to nobody a seat by name: the seats of a vehicle with a deck are
/// walked to.
fn come_aboard(
    vehicle: &Vehicle,
    cid: ClientId,
    seat: u8,
    at: Vec3f,
    yaw: f32,
) -> Result<Place, &'static str> {
    let Some(deck) = &vehicle.kind.deck else {
        return pick_seat(vehicle, cid, seat).map(Place::Seat);
    };
    if vehicle.is_full() {
        return Err(FULL);
    }
    match seat {
        ANY_SEAT if cid == vehicle.owner && vehicle.helm().is_none() => Ok(Place::Seat(HELM)),
        ANY_SEAT | ON_DECK => {
            let here = vehicle.pose.to_local(at.x, at.z);
            deck.gangways_by(here, |g| g.ground)
                .first()
                .map(|g| Place::Deck(deck.at_gangway(g, rules::wrap_angle(yaw - vehicle.pose.yaw))))
                .ok_or(FULL)
        }
        _ => Err(COME_ABOARD_FIRST),
    }
}

/// Where a `Board` for `seat` puts someone already aboard `vehicle` at
/// `place`, facing `yaw` in the world. Without a deck, in any other free
/// seat: everyone reaches every seat of a small hull. With one, `ON_DECK`
/// gets them up out of their seat where it is, and a seat (or, for
/// `ANY_SEAT`, the nearest free one) is taken from beside it
/// (`Deck::seat_in_reach`).
fn change_place(
    vehicle: &Vehicle,
    cid: ClientId,
    place: &Place,
    seat: u8,
    yaw: f32,
) -> Result<Place, &'static str> {
    let Some(deck) = &vehicle.kind.deck else {
        return pick_seat(vehicle, cid, seat).map(Place::Seat);
    };
    let seats = &vehicle.kind.seats;
    let standing = match place {
        Place::Deck(body) => *body,
        Place::Seat(n) => {
            let own = seats.get(*n as usize).ok_or(NO_SUCH_SEAT)?;
            deck.out_of_seat(own, rules::wrap_angle(yaw - vehicle.pose.yaw))
        }
    };
    let free = |n: usize| vehicle.seats.get(n).is_some_and(Option::is_none);
    match seat {
        ON_DECK => Ok(Place::Deck(standing)),
        ANY_SEAT => {
            let far = |s: &rules::Seat| P2::of(standing.pos).dist_to(P2::new(s.x, s.z));
            seats
                .iter()
                .enumerate()
                .filter(|(n, s)| free(*n) && deck.seat_in_reach(standing.pos, s))
                .min_by(|(_, a), (_, b)| far(a).total_cmp(&far(b)))
                .map(|(n, _)| Place::Seat(n as u8))
                .ok_or(NO_SEAT_NEAR)
        }
        _ => {
            let to = seats.get(seat as usize).ok_or(NO_SUCH_SEAT)?;
            if !free(seat as usize) {
                Err(SEAT_TAKEN)
            } else if !deck.seat_in_reach(standing.pos, to) {
                Err(SEAT_TOO_FAR)
            } else {
                Ok(Place::Seat(seat))
            }
        }
    }
}

/// `Board`: a vehicle gone aboard from the ground (or a boat from the water),
/// or another place taken by someone already aboard the same vehicle.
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
        // Already aboard: a move to another place on the same vehicle. Any
        // other id gets one answer, whether or not it names a vehicle.
        if a.vehicle != vid {
            refuse(&mut *parts.server, handlers::ABOARD_REFUSAL);
            return;
        }
        if seat == a.told_as() || (seat == ANY_SEAT && a.seat().is_some()) {
            refuse(&mut *parts.server, "You are already aboard.");
            return;
        }
        let Some(vehicle) = parts.vehicles.get_mut(&vid) else {
            // Aboard a vehicle that is gone: the next vehicle step sets the
            // body down (`step_vehicles`).
            return;
        };
        let wait = if vehicle.kind.deck.is_some() {
            VEHICLE_PLACE_COOLDOWN
        } else {
            VEHICLE_CHANGE_COOLDOWN
        };
        if conn
            .vehicle_changed_at
            .is_some_and(|t| now.saturating_duration_since(t) < wait)
        {
            refuse(&mut *parts.server, WAIT);
            return;
        }
        let to = match change_place(vehicle, cid, &a.place, seat, conn.yaw) {
            Ok(to) => to,
            Err(why) => {
                refuse(&mut *parts.server, why);
                return;
            }
        };
        take_place(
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
    let (at, yaw, terrain) = (conn.pos, conn.yaw, parts.terrain);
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
    let to = match come_aboard(vehicle, cid, seat, at, yaw) {
        Ok(to) => to,
        Err(why) => {
            refuse(&mut *parts.server, why);
            return;
        }
    };
    take_place(
        &mut *parts.server,
        &mut *parts.connections,
        in_world,
        cid,
        vehicle,
        to,
        now,
    );
    boarded.push(cid);
    let line = match to {
        Place::Seat(HELM) => format!("You take the helm of the {}.", kind.name),
        Place::Seat(_) => format!("You board the {}.", kind.name),
        Place::Deck(_) => format!("You come aboard the {}.", kind.name),
    };
    tracing::info!(char_id = cid, vehicle = vid, ?to, "vehicle boarded");
    handlers::send_system_line(&mut *parts.server, cid, &line);
}

/// `Disembark`: off the vehicle by the way `way_off` finds from where the
/// body is aboard it: down a gangway, or under the vehicle's middle. From an
/// air vehicle only where it is low over the ground: no drop a body could
/// steer onto a top. (An air vehicle nobody flies then comes to rest on its
/// floor: the vehicle step.) From a boat always, into the water.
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
    if vehicle.kind.medium == Medium::Air && !is_low(parts.terrain, vehicle) {
        handlers::send_refusal(&mut *parts.server, cid, TOO_HIGH);
        return;
    }
    let from = match a.place {
        Place::Deck(body) => P2::of(body.pos),
        Place::Seat(n) => vehicle
            .kind
            .seats
            .get(n as usize)
            .map_or(P2::new(0.0, 0.0), |s| P2::new(s.x, s.z)),
    };
    // By a gangway or under the vehicle, or not at all: the last spot that
    // answered may be far back along the way it came. (A boat lies only where
    // a swimmer could be, so there is room under it; its refusal is a guard.)
    let Some(spot) = rules::way_off(parts.terrain, vehicle.kind, vehicle.pose, from) else {
        handlers::send_refusal(
            &mut *parts.server,
            cid,
            match vehicle.kind.medium {
                Medium::Air => NO_LANDING,
                Medium::Water => NO_ROOM_TO_CLIMB_OUT,
            },
        );
        return;
    };
    set_down(&mut *parts.server, cid, conn, spot);
    conn.vehicle_changed_at = Some(now);
    vehicle.leave(cid);
    if vehicle.is_empty() {
        vehicle.empty_since = Some(now);
    }
    // (An air vehicle nobody flies now comes to rest in this tick's vehicle
    // step, whichever place its driver left it from: `step_vehicles`, 3.)
    if a.seat() == Some(HELM) {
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

/// End a vehicle: everyone aboard is set down, the players who could see it
/// are told it is gone, and it leaves the world.
///
/// However it ends, an air vehicle that is low is one that has landed: they
/// are set down on the ground it is low over (`landed_on`), where it could have
/// been put away, and nobody has fallen. From anywhere else, and from a boat,
/// they are set down at its set-down spot (asked again as it is used). An
/// owner whose deed went while they rode up there pays what a fall from the
/// vehicle's height costs (nothing over water deep enough to catch one): they
/// had it under them and let it go. Its height is over the floor under its
/// hull or over the spot they are set down at, whichever is more: on a top
/// nobody walks up to, with that spot in the valley, the first is nothing.
/// Nobody else pays: a passenger lost nothing and could have ridden down, and
/// a boat is no height over anything.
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
    let flies = vehicle.kind.medium == Medium::Air;
    let landed = landed_on(terrain, &vehicle);
    let spot = landed
        .unwrap_or_else(|| checked_set_down(terrain, Some(vehicle.kind.medium), vehicle.set_down));
    let name = &vehicle.kind.name;
    let middle = vehicle.pose.pos;
    let in_the_air = flies && landed.is_none();
    let height = if in_the_air {
        vehicle
            .height_over_floor(terrain)
            .max(middle.y - spot.y)
            .max(0.0)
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
    // 1. The places aboard and the bodies in them agree. A seat whose body
    //    has gone (a port, a death, a logout: each takes the body off on its
    //    own side) is free again, and so is a walker's place; a body aboard a
    //    vehicle that is gone, or in a place that is not its own, is set down
    //    where it was last told it would be.
    for vehicle in parts.vehicles.values_mut() {
        let id = vehicle.id;
        let place_of = |cid: ClientId| {
            parts
                .connections
                .get(&cid)
                .and_then(|c| c.aboard.as_ref())
                .filter(|a| a.vehicle == id)
        };
        for (n, seat) in vehicle.seats.iter_mut().enumerate() {
            let holds = seat
                .and_then(place_of)
                .is_some_and(|a| a.seat().is_some_and(|s| s as usize == n));
            if !holds {
                *seat = None;
            }
        }
        vehicle
            .walkers
            .retain(|cid| place_of(*cid).is_some_and(|a| a.on_deck().is_some()));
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
        let held = parts
            .vehicles
            .get(&a.vehicle)
            .is_some_and(|v| match a.place {
                Place::Seat(n) => v.seats.get(n as usize) == Some(&Some(*cid)),
                Place::Deck(_) => v.kind.deck.is_some() && v.walkers.contains(cid),
            });
        if !held {
            tracing::error!(
                char_id = conn.char_id,
                vehicle = a.vehicle,
                seat = a.told_as(),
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
    //    current alone. A vehicle with nobody at the helm takes no step: a
    //    boat lies where it was left, and an air vehicle hangs where it was
    //    left or, low over its floor, comes to rest on it.
    for vehicle in parts.vehicles.values_mut() {
        let Some(driver) = vehicle.helm().and_then(|cid| parts.connections.get(&cid)) else {
            vehicle.speed_now = 0.0;
            // Nobody's Move is in this pose (the wire's word for it: 0).
            vehicle.driver_ack = 0;
            // Nobody flies it. Low over the floor under its hull, an air
            // vehicle comes to rest on it, however its helm emptied (its
            // driver stepped down, got up to walk the deck, took another
            // seat, died, was ported off or left the world): `rest_pose`.
            // Looked at once, when the helm empties. Where it was let go is
            // told this tick, not at the next keepalive: its driver's client
            // drew it by its own prediction until now, and every other drew
            // it under way.
            if std::mem::take(&mut vehicle.flown) {
                vehicle.last_sent_at = None;
                if let Some(rest) = rules::rest_pose(parts.terrain, vehicle.kind, vehicle.pose) {
                    vehicle.pose = rest;
                    vehicle.sequence = vehicle.sequence.wrapping_add(1);
                }
            }
            continue;
        };
        vehicle.flown = true;
        let fresh = driver.linkdead_since.is_none()
            && driver
                .last_move_received
                .is_some_and(|t| now.saturating_duration_since(t) < STALE_MOVE_THRESHOLD);
        // (A driver who is held steers nothing: `acting_direction`.)
        let (dir, want_yaw) = if fresh {
            (driver.acting_direction(now), driver.yaw)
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
                    handlers::send_riders(&mut *parts.server, *cid, vehicle, &*parts.connections);
                } else if saw && !sees {
                    handlers::send_entity_despawn(&mut *parts.server, *cid, vehicle.id);
                }
            }
            vehicle.cell = cell;
        }
    }
    // 4. Everyone aboard is where their seat is, or where their own step on
    //    the deck takes them, and knows where they would be set down: a
    //    vehicle that has landed is one they could step off, whatever takes
    //    them from it. (Saved, or dead, aboard a ship that lay on a hill by
    //    her bow they were back wherever her middle had last been over ground
    //    to stand on, the far side of a lake; the review of 2026-12-23.)
    for vehicle in parts.vehicles.values().filter(|v| !v.is_empty()) {
        let set_down = landed_on(parts.terrain, vehicle).unwrap_or(vehicle.set_down);
        if let Some(deck) = &vehicle.kind.deck {
            for cid in &vehicle.walkers {
                if let Some(conn) = parts.connections.get_mut(cid) {
                    if let Some(a) = conn.aboard.as_mut() {
                        a.set_down = set_down;
                    }
                    walk_the_deck(&mut *parts.server, conn, vehicle, deck, now, dt, in_world);
                }
            }
        }
        for (n, seat) in vehicle.seats.iter().enumerate() {
            let (Some(cid), Some(place)) = (seat, vehicle.kind.seats.get(n)) else {
                continue;
            };
            let Some(conn) = parts.connections.get_mut(cid) else {
                continue;
            };
            if let Some(a) = conn.aboard.as_mut().filter(|a| a.vehicle == vehicle.id) {
                a.vehicle_pos = vehicle.pose.pos;
                a.set_down = set_down;
                conn.pos = vehicle.pose.seat(place);
                conn.vertical = fall::Vertical::default();
            }
        }
    }
}

/// What a player who crossed a view line is told of the vehicles: each one
/// in a cell that came into their view is shown, with who is aboard it
/// (`handlers::send_riders`), and each in a cell that left it is told gone.
/// (Vehicles are not in the grid: each carries its cell.)
pub(in crate::world) fn show_vehicles_at_crossing(
    server: &mut RenetServer,
    connections: &HashMap<ClientId, PerConnection>,
    vehicles: &HashMap<EntityId, Vehicle>,
    mover: ClientId,
    gained: &[aoi::Cell],
    lost: &[aoi::Cell],
) {
    for vehicle in vehicles.values() {
        if gained.contains(&vehicle.cell) {
            handlers::send_vehicle_spawn(server, std::slice::from_ref(&mover), vehicle);
            handlers::send_riders(server, mover, vehicle, connections);
        } else if lost.contains(&vehicle.cell) {
            handlers::send_entity_despawn(server, mover, vehicle.id);
        }
    }
}

/// One body's tick on a deck: the direction its last Move carried, in the
/// deck's frame, at the speed it would walk at on the ground, as the deck
/// takes it (`Deck::step`); then its place and facing in the world, from the
/// vehicle's pose of this same tick. A body whose Moves have stopped coming,
/// or whose link is down, stands where it is (and comes down from a jump).
fn walk_the_deck(
    server: &mut RenetServer,
    conn: &mut PerConnection,
    vehicle: &Vehicle,
    deck: &Deck,
    now: Instant,
    dt: f32,
    in_world: &[ClientId],
) {
    // (Nothing for a body that is held or dead, as on the ground.)
    let dir = conn.acting_direction(now);
    let held = buffs::is_rooted(&conn.active_buffs)
        || buffs::is_stunned(&conn.active_buffs)
        || buffs::is_mezzed(&conn.active_buffs);
    let jump = std::mem::take(&mut conn.jump_wanted) && !held && conn.hp > 0.0;
    let moving = dir.x != 0.0 || dir.z != 0.0;
    let reach = if moving {
        // A step stands a body up, as on the ground (`movement::move_body`).
        conn.is_sitting = false;
        if buffs::end_on_move(&mut conn.active_buffs) {
            handlers::fan_out_buff_snapshot(server, in_world, conn);
        }
        movement::run_speed(conn) * dt
    } else {
        0.0
    };
    let Some(aboard) = conn.aboard.as_mut() else {
        return;
    };
    let Place::Deck(body) = &mut aboard.place else {
        return;
    };
    let jumped = deck.step(body, (dir.x * reach, dir.z * reach), jump, dt);
    let OnDeck { pos, yaw, .. } = *body;
    aboard.vehicle_pos = vehicle.pose.pos;
    conn.pos = vehicle.pose.place(pos);
    conn.yaw = rules::wrap_angle(vehicle.pose.yaw + yaw);
    // Its jump and its fall are the deck's: in the world it is carried.
    conn.vertical = fall::Vertical::default();
    conn.swimming = false;
    if jumped {
        conn.is_sitting = false;
        conn.jump_taken = true;
    }
}

pub(in crate::world) fn relay_vehicles(
    parts: &mut VehicleParts<'_>,
    now: Instant,
    in_world: &[ClientId],
) {
    // Whoever's place aboard changed since they and the players in view were
    // last told is told now (going aboard, leaving, moving to another seat,
    // getting up).
    for cid in in_world {
        let Some(conn) = parts.connections.get_mut(cid) else {
            continue;
        };
        let aboard = conn.aboard.map(|a| (a.vehicle, a.told_as()));
        if aboard == conn.aboard_told {
            continue;
        }
        conn.aboard_told = aboard;
        // (The telling carries where on the deck they stand.)
        conn.deck_sent = conn
            .aboard
            .as_ref()
            .and_then(Aboard::on_deck)
            .map(|body| (body.pos, body.yaw, now));
        let visible = parts.aoi.entities_visible_from(conn.aoi_cell);
        let recipients: Vec<ClientId> = in_world
            .iter()
            .filter(|peer| *peer == cid || visible.contains(*peer))
            .copied()
            .collect();
        handlers::send_player_aboard(&mut *parts.server, &recipients, conn);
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
    // Where everyone on a deck is on it. To themself every tick, as on the
    // ground (their client checks its own walk against it); to the players
    // who can see them when they have moved or turned on it, with a
    // keepalive: a crowd that stands on a deck while it flies across the zone
    // sends next to nothing.
    for vehicle in parts.vehicles.values() {
        if vehicle.walkers.is_empty() {
            continue;
        }
        let watching = viewers(parts.connections, parts.aoi, in_world, vehicle.cell);
        for cid in &vehicle.walkers {
            let Some(conn) = parts.connections.get_mut(cid) else {
                continue;
            };
            let Some(&OnDeck { pos, yaw, .. }) = conn.aboard.as_ref().and_then(Aboard::on_deck)
            else {
                continue;
            };
            let due = conn.deck_sent.is_none_or(|(sent, facing, at)| {
                pos.distance_to(sent) > DECK_MOVED
                    || rules::wrap_angle(yaw - facing).abs() > DECK_TURNED
                    || now.saturating_duration_since(at) >= rules::VEHICLE_KEEPALIVE
            });
            let to: &[ClientId] = if due {
                conn.deck_sent = Some((pos, yaw, now));
                &watching
            } else {
                &[]
            };
            handlers::send_passenger_position(&mut *parts.server, to, conn);
            if conn.in_world && !to.contains(cid) {
                handlers::send_passenger_position(
                    &mut *parts.server,
                    std::slice::from_ref(cid),
                    conn,
                );
            }
        }
    }
}

#[cfg(test)]
mod cost;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::connection::Flight;
    use crate::world::VEHICLE_LAND_HEIGHT;
    use protocol::world::ServerWorldMsg;

    fn conn_at(now: Instant) -> PerConnection {
        PerConnection::from_spawn(crate::world::connection::tests::test_spawn(), now)
    }

    fn seated(conn: &mut PerConnection) {
        conn.aboard = Some(Aboard {
            vehicle: protocol::world::VEHICLE_ID_BASE,
            place: Place::Seat(1),
            vehicle_pos: conn.pos,
            set_down: conn.pos,
        });
    }

    /// A mob hunts whoever it is after and whoever is on its list, a root's
    /// worth or more; not a name with nothing against it, nor for a mob that
    /// is a pet or dead.
    #[test]
    fn a_mob_hunts_who_it_hates() {
        let now = Instant::now();
        let who: ClientId = 7;
        let mob = || {
            Entity::from_spawn(
                0,
                Vec3f::ZERO,
                crate::world::zones::MobTemplate {
                    name: "Camp Mob".into(),
                    level: 5,
                    hp: 100.0,
                    dmg: 5,
                    xp: 0,
                    speed: 3.0,
                    aggro: 10.0,
                    leash: None,
                    melee_range: None,
                    attack_interval: None,
                    named_id: None,
                    faction: None,
                    alignment: None,
                    faction_hit: None,
                    opens_doors: None,
                    assist: None,
                },
                now,
            )
        };
        let hunted = |e: Entity| is_hunted(&HashMap::from([(e.id, e)]), who);
        assert!(!hunted(mob()));
        let mut after_them = mob();
        after_them.target = Some(who as EntityId);
        assert!(hunted(after_them));
        let mut rooted = mob();
        rooted.resent(who as EntityId, 0.0);
        assert!(hunted(rooted));
        let mut nothing = mob();
        nothing.threat.insert(who as EntityId, 0.0);
        assert!(!hunted(nothing));
        let mut a_pet = mob();
        a_pet.resent(who as EntityId, 9.0);
        a_pet.owner = Some(8);
        assert!(!hunted(a_pet));
        let mut dead = mob();
        dead.resent(who as EntityId, 9.0);
        dead.transition(EnemyState::Dead, now);
        assert!(!hunted(dead));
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
        // What the world does to a body is no fight: a fall, drowning.
        conn.note_hurt(now);
        assert!(conn.last_damaged_at.is_some());
        assert_eq!(
            board_refusal(&conn, false, now),
            None,
            "hurt by the ground or the water, and refused a seat for a fight"
        );
        conn.note_damage_taken(now);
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
        conn.struck_a_player_at = Some(later);
        assert_eq!(
            board_refusal(&conn, false, later),
            Some(IN_COMBAT),
            "and a bite of their pet's: nothing touches them in a seat"
        );
        conn.struck_a_player_at = None;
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
            place: Place::Seat(HELM),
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
            a.place = Place::Seat(HELM);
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

    /// An airship is put away where she is low, and everyone aboard is set
    /// down on the ground she is low over: in the valley under her middle,
    /// with her bow over a cliff's top on that top, never 40 m under her at no
    /// cost.
    #[test]
    fn a_vehicle_is_put_away_onto_the_ground_it_is_low_over() {
        let (nobodys, terrain) = (rules::tests::cliff(), rules::tests::cliff_with_a_way_up());
        let (mut ship, _) = airship();
        let mut landed_at = |terrain: &Terrain, y: f32, z: f32| {
            ship.pose.pos = Vec3f { x: 0.0, y, z };
            landing(terrain, &ship).map(|spot| (spot.y, spot.z))
        };
        let on_top = landed_at(&terrain, 20.0, -3.0).expect("low over the cliff's top");
        assert!((on_top.0 - 20.0).abs() < 1e-3, "set down at {on_top:?}");
        assert_eq!(landed_at(&terrain, 2.0, 20.0), Ok((0.0, 20.0)), "below it");
        assert_eq!(landed_at(&terrain, 18.0, 20.0), Err(TOO_HIGH));
        // Over a top nobody walks up to, not at all.
        assert_eq!(landed_at(&nobodys, 40.0, -3.0), Err(NO_LANDING));
    }

    /// A ship ends with her owner and a guest on the deck: over a cliff's
    /// edge, low over the top by her bow; at rest on a slope with her bow
    /// uphill and her middle 8 m over the ground; and over the edge of a top
    /// nobody walks up to.
    ///
    /// Where she could be put away nobody has fallen, whatever ends her: they
    /// are set down on the ground she is low over. (With her deed gone over
    /// the edge they were set down at the foot of it, first for nothing, then
    /// with her owner paying for the 20 m; and so her owner paid for a fall
    /// from her rest on a slope. The reviews of 2026-12-23.) Where she could
    /// not be, nobody has the 40 m to the valley's floor for nothing: with
    /// her deed gone they are set down there, and her owner pays for it.
    #[test]
    fn a_ship_that_ends_was_put_away_or_her_owner_falls() {
        for (what, terrain, z) in &over_drops() {
            for why in [Ending::PutAway, Ending::DeedLost, Ending::OwnerGone] {
                let start = Instant::now();
                let now = start + VEHICLE_CHANGE_COOLDOWN * 2;
                let mut server = RenetServer::new(crate::world::connection_config());
                let (owner, guest): (ClientId, ClientId) = (1, 2);
                let (ship, mut connections) = at_rest_with(terrain, *z, [owner, guest], start);
                let (base, under) = (ship.pose.pos.y, ship.set_down.y);
                assert!(base - under > 7.0, "{what}: her middle is over a drop");
                let vid = ship.id;
                let mut vehicles = HashMap::from([(vid, ship)]);
                let mut parts = VehicleParts {
                    server: &mut server,
                    connections: &mut connections,
                    enemies: &mut HashMap::new(),
                    vehicles: &mut vehicles,
                    aoi: &AoiGrid::default(),
                    terrain,
                };
                if why == Ending::PutAway {
                    put_away(&mut parts, owner, vid, now, &[owner, guest]);
                } else {
                    end_vehicle(&mut parts, vid, why, now, &[owner, guest]);
                }
                let (theirs, others) = (&connections[&owner], &connections[&guest]);
                let could_be_put_away = *what != "mesa";
                if why == Ending::PutAway && !could_be_put_away {
                    assert!(
                        vehicles.contains_key(&vid) && theirs.aboard.is_some(),
                        "put away over nowhere to be set down"
                    );
                    continue;
                }
                assert!(vehicles.is_empty(), "{what}, {why:?}: she is gone");
                for conn in [theirs, others] {
                    let fell = base - conn.pos.y;
                    assert!(
                        conn.aboard.is_none()
                            && if could_be_put_away {
                                fell <= VEHICLE_LAND_HEIGHT + 1e-2
                            } else {
                                (conn.pos.y - under).abs() < 1e-2
                            },
                        "{what}, {why:?}: set down {fell} m under her"
                    );
                }
                let pays = !could_be_put_away && why == Ending::DeedLost;
                let cost = if pays {
                    fall::damage(base - under)
                } else {
                    0.0
                };
                assert_eq!(
                    900.0 - theirs.hp,
                    cost,
                    "{what}, {why:?}: what her owner paid"
                );
                assert_eq!(others.hp, 900.0, "{what}, {why:?}: a guest pays nothing");
            }
        }
    }

    /// Where an airship may lie with her middle over a drop: over a cliff's
    /// edge, low over the top by her bow; on a slope with her bow uphill; and
    /// over the edge of a top nobody walks up to, where nobody may be set
    /// down. What it is, the ground, and where along it she is.
    fn over_drops() -> [(&'static str, Terrain, f32); 3] {
        let (n, cell) = (40usize, 2.0f32);
        let heights = (0..=n)
            .flat_map(|iz| (0..=n).map(move |_| 60.0 - 0.7 * iz as f32 * cell))
            .collect();
        let slope = Terrain::from_heights(n, cell, [0.0; 3], -30.0, heights).expect("a slope");
        [
            ("edge", rules::tests::cliff_with_a_way_up(), -3.0),
            ("slope", slope, 0.0),
            ("mesa", rules::tests::cliff(), -3.0),
        ]
    }

    /// An airship at rest over the ground at `z`, the first of `who` her
    /// owner, all of them on her deck.
    fn at_rest_with(
        terrain: &Terrain,
        z: f32,
        who: [ClientId; 2],
        start: Instant,
    ) -> (Vehicle, HashMap<ClientId, PerConnection>) {
        let (mut ship, deck) = airship();
        ship.owner = who[0];
        ship.pose.pos = Vec3f { x: 0.0, y: 80.0, z };
        ship.pose.pos.y -= ship.height_over_floor(terrain);
        // As the vehicle step leaves it: under her middle.
        ship.set_down = terrain.ground_vec(ship.pose.pos);
        let mut connections = HashMap::new();
        for cid in who {
            let mut spawn = crate::world::connection::tests::test_spawn();
            spawn.char_id = cid as i64;
            (spawn.hp, spawn.max_hp) = (900.0, 900.0);
            let mut conn = PerConnection::from_spawn(spawn, start);
            conn.ready = true;
            conn.in_world = true;
            (conn.hp, conn.max_hp) = (900.0, 900.0);
            step_aboard(&mut conn, &ship, deck, 0);
            ship.walkers.push(cid);
            connections.insert(cid, conn);
        }
        (ship, connections)
    }

    /// Whoever is aboard a ship that has landed is on the ground she is low
    /// over in everything the server makes of them: a save (a logout, a camp,
    /// the checkpoint before a crash) and a death leave them there, where they
    /// could have stepped off her. Up in the air, and over nowhere to be set
    /// down, it is her set-down spot.
    #[test]
    fn whoever_is_left_aboard_a_landed_ship_is_on_the_ground_she_is_low_over() {
        let dt = crate::world::TICK_DT.as_secs_f32();
        for (what, terrain, z) in &over_drops() {
            for up in [0.0f32, 2.5, 6.0] {
                let start = Instant::now();
                let mut server = RenetServer::new(crate::world::connection_config());
                let (owner, guest): (ClientId, ClientId) = (1, 2);
                let (mut ship, mut connections) = at_rest_with(terrain, *z, [owner, guest], start);
                ship.pose.pos.y += up;
                let (vid, base, under) = (ship.id, ship.pose.pos.y, ship.set_down.y);
                let conn = connections.get_mut(&owner).expect("her owner");
                conn.inventory
                    .add_item(ship.deed, 1)
                    .expect("room for the deed");
                // (Steep as the slope is, two metres up is a drop from any
                // part of her: nobody gets off there either.)
                let landed = match *what {
                    "edge" => up <= VEHICLE_LAND_HEIGHT,
                    "slope" => up == 0.0,
                    _ => false,
                };
                assert_eq!(landing(terrain, &ship).is_ok(), landed, "{what}, {up} m up");
                let mut vehicles = HashMap::from([(vid, ship)]);
                step_vehicles(
                    &mut VehicleParts {
                        server: &mut server,
                        connections: &mut connections,
                        enemies: &mut HashMap::new(),
                        vehicles: &mut vehicles,
                        aoi: &AoiGrid::default(),
                        terrain,
                    },
                    start,
                    dt,
                    &[owner, guest],
                );
                let on_the_ground = |at: Vec3f| {
                    let ground = (at.y - terrain.ground(at.x, at.z)).abs() < 1e-2;
                    let off = base - at.y;
                    ground
                        && if landed {
                            off <= VEHICLE_LAND_HEIGHT + 1e-2
                        } else {
                            (at.y - under).abs() < 1e-2
                        }
                };
                for (cid, conn) in &connections {
                    assert!(conn.aboard.is_some(), "{what}: player {cid} is aboard");
                    let saved = conn.saved_pos();
                    assert!(
                        on_the_ground(saved),
                        "{what}, {up} m up: player {cid} would be saved at {saved:?}, her base \
                         at {base}, her set-down spot at {under}"
                    );
                }
                connections.get_mut(&guest).expect("the guest").hp = 0.0;
                set_down_the_dying(&mut server, &mut connections, terrain);
                let dead = &connections[&guest];
                assert!(
                    dead.aboard.is_none() && on_the_ground(dead.pos),
                    "{what}, {up} m up: the guest lies dead at {:?}",
                    dead.pos
                );
            }
        }
    }

    /// A body set down from a vehicle asks for nothing on the ground: the
    /// direction and the jump its last Move left were made for the deck, in
    /// the deck's own frame.
    #[test]
    fn a_body_set_down_from_a_deck_asks_for_nothing_on_the_ground() {
        let now = Instant::now();
        let mut server = RenetServer::new(crate::world::connection_config());
        let (ship, deck) = airship();
        let mut conn = conn_at(now);
        conn.last_move_received = Some(now);
        step_aboard(&mut conn, &ship, deck, 0);
        conn.latest_direction = Vec3f {
            x: 0.0,
            y: 0.0,
            z: -1.0,
        };
        conn.jump_wanted = true;
        set_down(&mut server, 7, &mut conn, Vec3f::ZERO);
        assert!(conn.aboard.is_none());
        let dir = conn.acting_direction(now);
        assert!(dir.x == 0.0 && dir.y == 0.0 && dir.z == 0.0, "it walks on");
        assert!(!conn.jump_wanted, "it jumps where it is put");
        // On foot a port leaves a walk as it was (the keys are still held).
        conn.latest_direction = Vec3f {
            x: 1.0,
            y: 0.0,
            z: 0.0,
        };
        conn.teleport_to(Vec3f::ZERO);
        assert_eq!(conn.acting_direction(now).x, 1.0);
    }

    /// A spell being cast ends where its caster takes a place aboard: the
    /// bar is gone and stamped as broken, so no release of it casts anything,
    /// from the seat or after stepping off.
    #[test]
    fn a_spell_being_cast_ends_where_its_caster_goes_aboard() {
        let now = Instant::now();
        let began = now - std::time::Duration::from_millis(400);
        let mut server = RenetServer::new(crate::world::connection_config());
        let (mut ship, deck) = airship();
        let cid: ClientId = 7;
        let mut connections: HashMap<ClientId, PerConnection> = HashMap::new();
        let mut conn = conn_at(now);
        conn.cast_spell_name = "Healing Light".to_string();
        conn.cast_total_duration = 1.2;
        conn.cast_set_at = Some(began);
        connections.insert(cid, conn);
        let place = Place::Deck(deck.at_gangway(&deck.gangways[0], 0.0));
        take_place(
            &mut server,
            &mut connections,
            &[],
            cid,
            &mut ship,
            place,
            now,
        );
        let conn = &connections[&cid];
        assert!(conn.aboard.is_some(), "aboard");
        assert!(
            conn.cast_spell_name.is_empty()
                && conn.cast_set_at.is_none()
                && conn.cast_total_duration == 0.0,
            "the bar ran on aboard: {:?} since {:?}",
            conn.cast_spell_name,
            conn.cast_set_at
        );
        assert!(
            conn.cast_interrupted_at.is_some_and(|t| t >= began),
            "a release of the bar begun before boarding is refused"
        );
        // Nothing being cast, nothing is stamped: a change of place aboard is
        // no interrupt of a cast that never was.
        let mut idle = conn_at(now);
        idle.cast_interrupted_at = None;
        connections.insert(9, idle);
        take_place(&mut server, &mut connections, &[], 9, &mut ship, place, now);
        assert!(connections[&9].cast_interrupted_at.is_none());
    }

    /// What a connected client was sent on the ordered channel since it was
    /// last asked.
    fn heard(
        server: &mut RenetServer,
        cid: ClientId,
        ear: &mut renet::RenetClient,
    ) -> Vec<ServerWorldMsg> {
        server
            .process_local_client(cid, ear)
            .expect("a client that is connected");
        let mut out = Vec::new();
        while let Some(bytes) = ear.receive_message(crate::world::CHANNEL_SYSTEM) {
            let (msg, _) = bincode::serde::decode_from_slice::<ServerWorldMsg, _>(
                &bytes,
                bincode::config::standard(),
            )
            .expect("a message the client can read");
            out.push(msg);
        }
        out
    }

    /// The vehicle shown, then each of `riders` in their place aboard it,
    /// and nothing else.
    fn shown_with(msgs: &[ServerWorldMsg], vid: EntityId, riders: &[(ClientId, u8)]) -> bool {
        let spawned =
            matches!(msgs.first(), Some(ServerWorldMsg::VehicleSpawn { id, .. }) if *id == vid);
        let aboard: Vec<(u64, u8)> = msgs
            .iter()
            .skip(1)
            .filter_map(|m| match m {
                ServerWorldMsg::PlayerAboard {
                    id, vehicle, seat, ..
                } if *vehicle == Some(vid) => Some((*id, *seat)),
                _ => None,
            })
            .collect();
        let want: Vec<(u64, u8)> = riders.iter().map(|(cid, seat)| (*cid, *seat)).collect();
        spawned && aboard == want && msgs.len() == 1 + riders.len()
    }

    /// A vehicle shown to someone where view lines are crossed is shown with
    /// who is aboard it: when it flies into their view (the vehicle step),
    /// and when they come into view of it (the movement step). A spawn
    /// carries no riders, and a client told a vehicle is gone takes everyone
    /// off it: a watcher and a vehicle that crossed a line in the same tick
    /// left the watcher looking at riders standing in the air where the
    /// vehicle had been.
    #[test]
    fn a_vehicle_shown_at_a_crossing_is_shown_with_who_is_aboard() {
        let now = Instant::now();
        let dt = crate::world::TICK_DT.as_secs_f32();
        let mut server = RenetServer::new(crate::world::connection_config());
        let (mut ship, deck) = airship();
        let (driver, walker, viewer): (ClientId, ClientId, ClientId) = (1, 2, 3);
        let in_world = [driver, walker, viewer];
        // The ship 0.2 m west of the line between cells 1 and 2, heading
        // east; the viewer in cell 3, which sees cell 2 and not cell 1.
        let line = 2.0 * aoi::CELL_SIZE;
        ship.owner = driver;
        ship.pose = Pose {
            pos: Vec3f {
                x: line - 0.2,
                y: 30.0,
                z: 10.0,
            },
            yaw: 0.0,
        };
        ship.set_down = Vec3f {
            x: line - 0.2,
            y: 0.0,
            z: 10.0,
        };
        ship.cell = aoi::cell_for(ship.pose.pos.x, ship.pose.pos.z);
        assert_eq!(ship.cell, (1, 0));
        let vid = ship.id;
        let mut aoi_grid = AoiGrid::default();
        let mut connections = HashMap::new();
        for cid in in_world {
            let mut spawn = crate::world::connection::tests::test_spawn();
            spawn.char_id = cid as i64;
            let mut conn = PerConnection::from_spawn(spawn, now);
            conn.ready = true;
            conn.in_world = true;
            conn.aoi_cell = if cid == viewer { (3, 0) } else { ship.cell };
            aoi_grid.insert(cid as EntityId, conn.aoi_cell);
            connections.insert(cid, conn);
        }
        {
            let conn = connections.get_mut(&driver).expect("the driver");
            conn.inventory
                .add_item(ship.deed, 1)
                .expect("room for the deed");
            conn.aboard = Some(Aboard {
                vehicle: vid,
                place: Place::Seat(HELM),
                vehicle_pos: ship.pose.pos,
                set_down: ship.set_down,
            });
            conn.aboard_told = Some((vid, HELM));
            conn.last_move_received = Some(now);
            conn.latest_direction = Vec3f {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            };
            ship.seats[HELM as usize] = Some(driver);
            let conn = connections.get_mut(&walker).expect("the walker");
            step_aboard(conn, &ship, deck, 0);
            conn.aboard_told = Some((vid, ON_DECK));
            ship.walkers.push(walker);
            connections.get_mut(&viewer).expect("the viewer").pos = Vec3f {
                x: 3.0 * aoi::CELL_SIZE + 10.0,
                y: 0.0,
                z: 10.0,
            };
        }
        let mut ear = server.new_local_client(viewer);
        let mut enemies = HashMap::new();
        let mut vehicles = HashMap::from([(vid, ship)]);
        let terrain = Terrain::flat(100, 10.0, 0.0);
        let riders = [(driver, HELM), (walker, ON_DECK)];

        // She flies into the viewer's view.
        step_vehicles(
            &mut VehicleParts {
                server: &mut server,
                connections: &mut connections,
                enemies: &mut enemies,
                vehicles: &mut vehicles,
                aoi: &aoi_grid,
                terrain: &terrain,
            },
            now,
            dt,
            &in_world,
        );
        assert_eq!(vehicles[&vid].cell, (2, 0), "she crossed the line");
        let msgs = heard(&mut server, viewer, &mut ear);
        assert!(
            shown_with(&msgs, vid, &riders),
            "flown into view, she is shown with who is aboard: {msgs:?}"
        );

        // The viewer comes into view of her; and leaves it.
        show_vehicles_at_crossing(&mut server, &connections, &vehicles, viewer, &[(2, 0)], &[]);
        let msgs = heard(&mut server, viewer, &mut ear);
        assert!(
            shown_with(&msgs, vid, &riders),
            "come into view of, she is shown with who is aboard: {msgs:?}"
        );
        show_vehicles_at_crossing(&mut server, &connections, &vehicles, viewer, &[], &[(2, 0)]);
        let msgs = heard(&mut server, viewer, &mut ear);
        assert!(
            matches!(msgs.as_slice(), [ServerWorldMsg::EntityDespawn { id }] if *id == vid),
            "left behind, she is told gone: {msgs:?}"
        );
        // Someone aboard her is not told their own place again.
        let mut own = server.new_local_client(walker);
        show_vehicles_at_crossing(&mut server, &connections, &vehicles, walker, &[(2, 0)], &[]);
        let msgs = heard(&mut server, walker, &mut own);
        assert!(
            shown_with(&msgs, vid, &[(driver, HELM)]),
            "the walker is told the driver's place and not their own: {msgs:?}"
        );
    }

    /// A vehicle whose helm is let go is told where it is in that same tick,
    /// and from then on only at its keepalive. Told at the next keepalive,
    /// up to half a second on, every client drew it where it had been and
    /// then jumped it most of the way to where it was.
    #[test]
    fn a_vehicle_whose_helm_is_let_go_is_told_at_once() {
        let started = Instant::now();
        let dt = crate::world::TICK_DT.as_secs_f32();
        let mut server = RenetServer::new(crate::world::connection_config());
        let (mut ship, _deck) = airship();
        let (driver, watcher): (ClientId, ClientId) = (1, 2);
        let in_world = [driver, watcher];
        // Too high to come to rest: she hangs where she is let go.
        ship.owner = driver;
        ship.pose.pos.y = 30.0;
        let vid = ship.id;
        let mut aoi_grid = AoiGrid::default();
        let mut connections = HashMap::new();
        for cid in in_world {
            let mut spawn = crate::world::connection::tests::test_spawn();
            spawn.char_id = cid as i64;
            let mut conn = PerConnection::from_spawn(spawn, started);
            conn.ready = true;
            conn.in_world = true;
            conn.aoi_cell = ship.cell;
            aoi_grid.insert(cid as EntityId, conn.aoi_cell);
            connections.insert(cid, conn);
        }
        {
            let conn = connections.get_mut(&driver).expect("the driver");
            conn.inventory
                .add_item(ship.deed, 1)
                .expect("room for the deed");
            conn.aboard = Some(Aboard {
                vehicle: vid,
                place: Place::Seat(HELM),
                vehicle_pos: ship.pose.pos,
                set_down: ship.set_down,
            });
            conn.aboard_told = Some((vid, HELM));
            ship.seats[HELM as usize] = Some(driver);
        }
        let mut ear = server.new_local_client(watcher);
        let mut enemies = HashMap::new();
        let mut vehicles = HashMap::from([(vid, ship)]);
        let terrain = Terrain::flat(100, 10.0, 0.0);
        // What the watcher hears of her in each tick: the driver's ack.
        let mut tick = |n: u32,
                        server: &mut RenetServer,
                        connections: &mut HashMap<ClientId, PerConnection>,
                        vehicles: &mut HashMap<EntityId, Vehicle>|
         -> Vec<u32> {
            let now = started + crate::world::TICK_DT * n;
            let mut parts = VehicleParts {
                server,
                connections,
                enemies: &mut enemies,
                vehicles,
                aoi: &aoi_grid,
                terrain: &terrain,
            };
            step_vehicles(&mut parts, now, dt, &in_world);
            relay_vehicles(&mut parts, now, &in_world);
            parts
                .server
                .process_local_client(watcher, &mut ear)
                .expect("a client that is connected");
            let mut acks = Vec::new();
            while let Some(bytes) = ear.receive_message(crate::world::CHANNEL_POSITION) {
                let (msg, _) = bincode::serde::decode_from_slice::<ServerWorldMsg, _>(
                    &bytes,
                    bincode::config::standard(),
                )
                .expect("a message the client can read");
                if let ServerWorldMsg::VehiclePosition { id, driver_ack, .. } = msg {
                    assert_eq!(id, vid);
                    acks.push(driver_ack);
                }
            }
            acks
        };
        // Driven, she is told every tick.
        for n in 0..3 {
            let heard = tick(n, &mut server, &mut connections, &mut vehicles);
            assert_eq!(heard.len(), 1, "tick {n}, at the helm: {heard:?}");
        }
        // The driver gets up from the wheel: in that tick she is told once
        // more, with nobody's Move in the telling.
        {
            let conn = connections.get_mut(&driver).expect("the driver");
            if let Some(a) = conn.aboard.as_mut() {
                a.place = Place::Seat(1);
            }
            let ship = vehicles.get_mut(&vid).expect("the ship");
            ship.seats[HELM as usize] = None;
            ship.seats[1] = Some(driver);
        }
        let heard = tick(3, &mut server, &mut connections, &mut vehicles);
        assert_eq!(
            heard,
            vec![0],
            "the tick her helm was let go, she is told where she is"
        );
        // And then at her keepalive, not before.
        let heard = tick(4, &mut server, &mut connections, &mut vehicles);
        assert!(
            heard.is_empty(),
            "parked, nothing the tick after: {heard:?}"
        );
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
            walkers: Vec::new(),
            set_down: Vec3f::ZERO,
            sequence: 0,
            driver_ack: 0,
            speed_now: 0.0,
            flown: false,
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

    /// An airship at the middle of the world with nobody aboard, and her deck.
    fn airship() -> (Vehicle, &'static Deck) {
        let kind = rules::kind("airship").expect("the airship ships");
        let ship = Vehicle {
            id: protocol::world::VEHICLE_ID_BASE,
            kind,
            owner: 1,
            deed: "res://data/loot/items/airship_bell.tres",
            pose: Pose {
                pos: Vec3f::ZERO,
                yaw: 0.0,
            },
            seats: vec![None; kind.seats.len()],
            walkers: Vec::new(),
            set_down: Vec3f::ZERO,
            sequence: 0,
            driver_ack: 0,
            speed_now: 0.0,
            flown: false,
            empty_since: None,
            cell: aoi::cell_for(0.0, 0.0),
            last_sent_at: None,
        };
        (ship, kind.deck.as_ref().expect("with a deck"))
    }

    /// Put a body on `ship`'s deck at the head of her nth gangway.
    fn step_aboard(conn: &mut PerConnection, ship: &Vehicle, deck: &Deck, gangway: usize) {
        conn.aboard = Some(Aboard {
            vehicle: ship.id,
            place: Place::Deck(deck.at_gangway(&deck.gangways[gangway], 0.0)),
            vehicle_pos: ship.pose.pos,
            set_down: ship.set_down,
        });
    }

    fn deck_body(conn: &PerConnection) -> OnDeck {
        *conn
            .aboard
            .as_ref()
            .and_then(Aboard::on_deck)
            .expect("on the deck")
    }

    /// Whoever comes aboard, and whoever gets up out of a seat, goes on facing the way they
    /// faced in the world, whatever way the ship points.
    #[test]
    fn a_body_keeps_its_facing_aboard_and_out_of_a_seat() {
        let (mut ship, _) = airship();
        ship.pose.yaw = 1.2;
        for yaw in [-3.0, 0.4, 2.9] {
            for (what, place) in [
                ("aboard", come_aboard(&ship, 9, ANY_SEAT, Vec3f::ZERO, yaw)),
                (
                    "out of a seat",
                    change_place(&ship, 9, &Place::Seat(1), ON_DECK, yaw),
                ),
            ] {
                let Ok(Place::Deck(body)) = place else {
                    panic!("{what}: not on the deck");
                };
                let faces = rules::wrap_angle(ship.pose.yaw + body.yaw);
                assert!(
                    rules::wrap_angle(faces - yaw).abs() < 1e-5,
                    "{what}: faces {faces} where it faced {yaw}"
                );
            }
        }
    }

    /// On a deck as on the ground (`movement::move_body`): a body that is rooted, stunned,
    /// mesmerized or dead takes no jump, and the one it asked for is dropped, not kept for
    /// when it is free; a step, not standing still, ends a hide and a feigned death and
    /// stands the body up; and what slows or speeds a body slows and speeds its walk.
    #[test]
    fn a_body_on_a_deck_is_held_slowed_and_seen_as_on_the_ground() {
        let now = Instant::now();
        let mut server = RenetServer::new(crate::world::connection_config());
        let (ship, deck) = airship();
        let buff = |effect| buffs::ActiveBuff {
            name: "Test".to_string(),
            effect,
            remaining: 60.0,
            tick_acc: 0.0,
            applied_at: now,
        };
        let mut tick = |conn: &mut PerConnection| {
            walk_the_deck(&mut server, conn, &ship, deck, now, 0.05, &[]);
            deck_body(conn)
        };
        let standing = || {
            let mut conn = conn_at(now);
            conn.last_move_received = Some(now);
            step_aboard(&mut conn, &ship, deck, 0);
            conn
        };

        let mut free = standing();
        free.jump_wanted = true;
        assert!(tick(&mut free).pos.y > deck.floor && free.jump_taken);
        for (what, effect, hp) in [
            ("rooted", Some(buffs::BuffEffect::Root), 100.0),
            ("stunned", Some(buffs::BuffEffect::Stun), 100.0),
            ("mesmerized", Some(buffs::BuffEffect::Mez), 100.0),
            ("dead", None, 0.0),
        ] {
            let mut conn = standing();
            conn.hp = hp;
            conn.active_buffs.extend(effect.map(buff));
            conn.jump_wanted = true;
            assert!(
                tick(&mut conn).pos.y == deck.floor && !conn.jump_taken,
                "a {what} body jumped"
            );
            conn.hp = 100.0;
            conn.active_buffs.clear();
            assert!(
                tick(&mut conn).pos.y == deck.floor && !conn.jump_taken,
                "a jump asked for while {what} was kept for later"
            );
            // Nor does it walk on the direction its last Move left.
            let mut conn = standing();
            conn.latest_direction = Vec3f {
                x: 0.0,
                y: 0.0,
                z: -1.0,
            };
            let from = deck_body(&conn).pos;
            assert!(
                tick(&mut conn).pos.distance_to(from) > 0.1,
                "it was not walking"
            );
            conn.hp = hp;
            conn.active_buffs.extend(effect.map(buff));
            let held_at = deck_body(&conn).pos;
            assert!(
                tick(&mut conn).pos.distance_to(held_at) < 1e-4,
                "a {what} body walked the deck"
            );
        }

        for effect in [buffs::BuffEffect::Stealth, buffs::BuffEffect::Feigned] {
            let mut conn = standing();
            conn.is_sitting = true;
            conn.active_buffs.push(buff(effect));
            let stood = tick(&mut conn).pos;
            assert!(
                conn.active_buffs.len() == 1 && conn.is_sitting,
                "still is still, whatever the ship does"
            );
            conn.latest_direction = Vec3f {
                x: 0.0,
                y: 0.0,
                z: -1.0,
            };
            assert!(tick(&mut conn).pos.distance_to(stood) > 0.1, "a step");
            assert!(
                conn.active_buffs.is_empty() && !conn.is_sitting,
                "{effect:?} outlasted a walk on the deck"
            );
        }

        let mut paces = Vec::new();
        for effect in [
            None,
            Some(buffs::BuffEffect::Snare { amount: 0.5 }),
            Some(buffs::BuffEffect::Speed { mult: 1.2 }),
        ] {
            let mut conn = standing();
            conn.active_buffs.extend(effect.map(buff));
            conn.latest_direction = Vec3f {
                x: 0.0,
                y: 0.0,
                z: -1.0,
            };
            let from = deck_body(&conn).pos;
            paces.push(tick(&mut conn).pos.distance_to(from));
        }
        assert!(
            (paces[1] - paces[0] * 0.5).abs() < 1e-4 && (paces[2] - paces[0] * 1.2).abs() < 1e-4,
            "a run, a snared one and a hasty one: {paces:?}"
        );
    }

    /// Someone standing still on a deck hears where they are every tick, as on the ground
    /// (their client holds its own walk against it), and everyone else hears it once a
    /// keepalive; someone who walks is heard by all, every tick.
    #[test]
    fn a_walker_hears_every_tick_and_the_rest_when_there_is_something_to_hear() {
        const TICKS: u32 = 40;
        let started = Instant::now();
        let mut server = RenetServer::new(crate::world::connection_config());
        let (mut ship, deck) = airship();
        let (stands, walks): (ClientId, ClientId) = (1, 2);
        let in_world = [stands, walks];
        let mut aoi = AoiGrid::default();
        let mut connections = HashMap::new();
        let mut ears = Vec::new();
        for (n, cid) in in_world.into_iter().enumerate() {
            let mut spawn = crate::world::connection::tests::test_spawn();
            spawn.char_id = cid as i64;
            let mut conn = PerConnection::from_spawn(spawn, started);
            conn.ready = true;
            conn.in_world = true;
            conn.aoi_cell = ship.cell;
            step_aboard(&mut conn, &ship, deck, n);
            aoi.insert(cid as EntityId, conn.aoi_cell);
            ship.walkers.push(cid);
            connections.insert(cid, conn);
            ears.push((cid, server.new_local_client(cid)));
        }
        let mut enemies = HashMap::new();
        let mut vehicles = HashMap::from([(ship.id, ship)]);
        let terrain = Terrain::flat(8, 10.0, 0.0);
        // How often each of them heard about each.
        let mut heard: HashMap<(ClientId, u64), u32> = HashMap::new();
        for tick in 0..TICKS {
            // (The step is a millimetre more than what is worth telling.)
            if let Some(Aboard {
                place: Place::Deck(body),
                ..
            }) = connections.get_mut(&walks).and_then(|c| c.aboard.as_mut())
            {
                body.pos.z -= DECK_MOVED + 0.001;
            }
            relay_vehicles(
                &mut VehicleParts {
                    server: &mut server,
                    connections: &mut connections,
                    enemies: &mut enemies,
                    vehicles: &mut vehicles,
                    aoi: &aoi,
                    terrain: &terrain,
                },
                started + crate::world::TICK_DT * tick,
                &in_world,
            );
            for (cid, ear) in &mut ears {
                server
                    .process_local_client(*cid, ear)
                    .expect("a client that is connected");
                while let Some(bytes) = ear.receive_message(crate::world::CHANNEL_POSITION) {
                    let (msg, _) = bincode::serde::decode_from_slice::<ServerWorldMsg, _>(
                        &bytes,
                        bincode::config::standard(),
                    )
                    .expect("a message the client can read");
                    if let ServerWorldMsg::PassengerPosition { id, .. } = msg {
                        *heard.entry((*cid, id)).or_default() += 1;
                    }
                }
            }
        }
        let times =
            |ear: ClientId, about: ClientId| heard.get(&(ear, about)).copied().unwrap_or_default();
        assert_eq!(times(stands, stands), TICKS, "one's own place, every tick");
        assert_eq!(times(walks, walks), TICKS);
        // (The first tick's word is the telling that they came aboard.)
        assert_eq!(times(stands, walks), TICKS - 1, "a walker, by everyone");
        let every = rules::VEHICLE_KEEPALIVE.as_millis() / crate::world::TICK_DT.as_millis();
        assert_eq!(
            u128::from(times(walks, stands)),
            u128::from(TICKS - 1) / every,
            "someone standing still, once a keepalive"
        );
    }
}
