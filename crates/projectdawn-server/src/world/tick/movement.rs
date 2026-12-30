//! Movement (steps 5 and 5b): each player's Move integrated once (the step on the
//! ground, the fall off an edge and the landing), then the area-of-interest crossings
//! that spawn and despawn what a mover can see.

use super::*;
use crate::world::fall;
use crate::world::obstacles::{Span, BODY_RADIUS, P2, STEP_UP};
use crate::world::terrain::DECK_EPS;
use crate::world::water;

/// A landing's consequences (`fall.rs`): the damage as a share of max HP, with
/// no armor, evasion or shield (the user's call of 2026-10-24), no attacker
/// and no credit to anyone; the player is told, and the ordinary damage marker
/// stands them and breaks a `/camp`. The HP bar follows on the resource fan,
/// and a death goes through the death sweep like any other, the corpse where
/// the body landed. A drop inside the safe height costs nothing and says
/// nothing, and so does a harmless one (a GM's `/fly off` in the air).
pub(super) fn land(
    server: &mut RenetServer,
    client_id: ClientId,
    conn: &mut PerConnection,
    landing: fall::Landing,
    now: Instant,
) {
    if landing.harmless {
        return;
    }
    let damage = fall::damage(landing.drop);
    if damage <= 0.0 {
        return;
    }
    conn.hp = (conn.hp - damage).max(0.0);
    regen::mark_dirty(conn);
    // (The ground struck no blow: `note_hurt`.)
    conn.note_hurt(now);
    handlers::send_system_line(
        server,
        client_id,
        &format!("You hit the ground hard for {} damage.", damage as i64),
    );
    tracing::info!(
        char_id = conn.char_id,
        drop_m = landing.drop,
        impact_mps = landing.impact_speed,
        damage,
        hp = conn.hp,
        "fall damage"
    );
}

/// Where a tick in the air leaves a body: its place, its fall, what it lands
/// with, and whether deep water has it.
struct Aloft {
    pos: Vec3f,
    vertical: fall::Vertical,
    landing: Option<fall::Landing>,
    afloat: bool,
}

/// A tick of `vertical` from `before` that ends over (x, z), onto a floor no
/// more than `up` over the body's feet. `None` where its head has no room for
/// the step up.
fn aloft(
    terrain: &crate::world::terrain::Terrain,
    mut vertical: fall::Vertical,
    before: Vec3f,
    (x, z): (f32, f32),
    up: f32,
    dt: f32,
) -> Option<Aloft> {
    let falling_to = fall::next_height(&vertical, before.y, dt);
    let ground = terrain.ground(x, z);
    // The floor it comes down onto: the ground, or a standable top no higher
    // than its feet now, or than it could step from the floor it was over (it
    // lands on a deck it falls onto, never on one above it), and one its rim is
    // over where it does not fit past it (`Terrain::body_floor`), and never
    // one it would not rest on (`Terrain::landing_floor`). A top over the
    // water catches it before the water does: a body falling onto a bridge
    // lands on the bridge.
    let floor_y = terrain.landing_floor(x, z, before.y, up);
    let on_a_top = floor_y > ground;
    if terrain.head_meets_underside(before, Vec3f { x, y: floor_y, z }) {
        return None;
    }
    // Deep water catches a fall (world/water.rs): where the water is at least
    // `CUSHION_DEPTH` deep, a body whose feet reach the floating height is
    // afloat there and the fall is over, at no cost. Shallower water catches
    // nothing: the fall goes on to the bed. A body let go already under the
    // surface (a GM flung, or out of flight, down there) is in the water where
    // it is; it is not carried up to the floating height (the walk soak's
    // find, 2026-12-01: such a body rose 13 m in a tick).
    let float = terrain
        .water_level(x, z)
        .filter(|level| level - ground >= water::CUSHION_DEPTH)
        .map(|level| level - water::FLOAT_DRAFT)
        .filter(|float| !(on_a_top && floor_y > *float));
    let afloat = |y: f32| {
        Some(Aloft {
            pos: Vec3f { x, y, z },
            vertical: fall::Vertical::default(),
            landing: None,
            afloat: true,
        })
    };
    if let Some(float) = float.filter(|float| falling_to <= *float) {
        return afloat(before.y.min(float));
    }
    let (mut y, landing) = fall::vertical_step(
        &mut vertical,
        before.y,
        floor_y,
        on_a_top || fall::is_floor(terrain.gradient(x, z)),
        before.xz_distance_to(Vec3f { x, y: before.y, z }),
        dt,
    );
    // A body going up stops under what hangs over it (a jump under a bridge or
    // an arch): its head never enters a solid from below.
    if y > before.y {
        let rises_to = terrain.rise_to(Vec3f { x, y: before.y, z }, y);
        if rises_to < y {
            y = rises_to;
            vertical.vy = vertical.vy.min(0.0);
        }
        // Held so under the floating height of deep water (a jump toward a
        // rising river's surface, stopped by an underside over it), the body
        // is in the water: afloat where it is, as a fall into it would be (the
        // walk soak's find, 2026-12-10).
        if float.is_some_and(|float| y <= float) {
            return afloat(y);
        }
    }
    Some(Aloft {
        pos: Vec3f { x, y, z },
        vertical,
        landing,
        afloat: false,
    })
}

/// Where a body on foot at `at` stands that stays where it is: on its footing
/// there, up a step with it only with room for its head.
fn standing(terrain: &crate::world::terrain::Terrain, at: Vec3f) -> Vec3f {
    let up = terrain.body_footing(at, at);
    if terrain.head_meets_underside(at, up) {
        Vec3f {
            y: terrain.body_floor(at.x, at.z, at.y, DECK_EPS),
            ..at
        }
    } else {
        up
    }
}

/// A tick in the air from `before` that goes toward (x, z). Where its head has
/// no room for the floor it would come onto there, its step is not taken and it
/// rises or falls where it was; and with none there either, down past it.
fn come_to(
    terrain: &crate::world::terrain::Terrain,
    vertical: fall::Vertical,
    before: Vec3f,
    over: (f32, f32),
    up: f32,
    dt: f32,
) -> Aloft {
    let here = (before.x, before.z);
    [(over, up), (here, up), (here, 0.0)]
        .into_iter()
        .find_map(|(over, up)| aloft(terrain, vertical, before, over, up, dt))
        .unwrap_or(Aloft {
            pos: before,
            vertical,
            landing: None,
            afloat: false,
        })
}

/// How far over the floating height a body may stand and still be taken for
/// one in the water (rounding, and the last step down a bank), metres.
const SWIM_ENTER_SLACK: f32 = 0.05;
/// Ground this little above a swimmer is no rise (rounding), metres.
const SWIM_RISE_SLACK: f32 = 0.02;
/// A swimmer that moved at least this far in a tick was swimming, not
/// treading water (the Swimming skill is trained by swimming), metres.
const SWAM_M: f32 = 0.002;

/// A body's run speed this tick, metres a second: the server's own speed buff
/// (Spirit of Wolf, Selos' Melody), snare (floored at `SNARE_SPEED_FLOOR` so
/// the player can still inch along) and encumbrance over `RUN_SPEED`. A
/// swimmer's speed is a share of it (world/water.rs). A body on a vehicle's
/// deck walks at it too (tick/vehicles.rs).
pub(super) fn run_speed(conn: &PerConnection) -> f32 {
    let speed_buff = buffs::speed_mult(&conn.active_buffs);
    let snare = buffs::snare_amount(&conn.active_buffs);
    let snare_mult = (1.0 - snare).max(crate::world::SNARE_SPEED_FLOOR);
    let (load_mult, _) = crate::world::encumbrance::for_conn(conn);
    RUN_SPEED * speed_buff * snare_mult * load_mult
}

/// One body's tick of movement (step 5 for one connection): the direction
/// the Move handler stored, at the speed the server decides, taken as the
/// body's state has it (dead, flying, falling, swimming or on the ground).
/// `run_movement` calls it for every ready connection, and the walk soak
/// (world/fuzzing.rs) through `run_body_step`.
fn move_body(
    server: &mut RenetServer,
    client_id: ClientId,
    conn: &mut PerConnection,
    terrain: &crate::world::terrain::Terrain,
    tick_health: &mut crate::world::health::TickHealth,
    now: Instant,
    dt: f32,
    in_world_recipients_now: &[ClientId],
) {
    // A body aboard a vehicle is where its seat is, or where its walk on the
    // deck took it: the vehicle step (tick/vehicles.rs), which runs just
    // before this one, put it there. It takes no step here, and a jump asked
    // for in a seat is dropped, not kept for the ground.
    if conn.aboard.is_some() {
        conn.jump_wanted = false;
        conn.swimming = false;
        conn.vertical = fall::Vertical::default();
        return;
    }
    let obstacles = terrain.obstacles();
    // Linkdead bodies are frozen: they stay in `connections` (vulnerable)
    // but read no direction, or a body that dropped mid-run would keep
    // drifting through the world for the whole linger window. One that
    // dropped in mid-air still falls and lands (fall.rs; the fall design's
    // ledger, row 4): pulling the cable is no way out of a fall.
    // (Nor does a body that is held, or dead: `acting_direction`.)
    let dir = conn.acting_direction(now);
    // Track 6: any non-zero move auto-stands the connection. The
    // client side of regen.gd already does this for the local
    // player; the server mirrors it so a Sit intent dropped on
    // the wire doesn't leave the server thinking the player is
    // seated while they're running around.
    // (Only a GM in flight ever carries a vertical; it stands them too.)
    if dir.x != 0.0 || dir.y != 0.0 || dir.z != 0.0 {
        conn.is_sitting = false;
        // Moving ends a feign death (standing up) and a hide (active
        // skills): the mobs that forgot or never noticed the player
        // may notice them now.
        if buffs::end_on_move(&mut conn.active_buffs) {
            handlers::fan_out_buff_snapshot(&mut *server, in_world_recipients_now, conn);
        }
    }
    // The server decides the speed (RUN_SPEED's note): its own speed
    // buff (Spirit of Wolf, Selos' Melody), snare (floored at 10% so
    // the player can still inch along) and encumbrance. The weight
    // is only worked out for a player who is actually moving, on foot (a
    // flier's speed is its own, below).
    let speed = if !conn.is_flying() && (dir.x != 0.0 || dir.z != 0.0) {
        run_speed(conn)
    } else {
        0.0
    };
    let before = conn.pos;
    let (dx, dz) = (dir.x * speed * dt, dir.z * speed * dt);
    // Whether the body is in swimming-depth water is found out afresh every
    // tick (world/water.rs): at or under the floating height over water
    // deeper than the draft. A body in the air over water is falling, not
    // swimming, until the water catches it.
    let float_here = terrain
        .float_height(before.x, before.z)
        .filter(|float| !conn.vertical.airborne && before.y <= *float + SWIM_ENTER_SLACK);
    conn.swimming = false;
    // The jump (docs/design/standing_on_scenery.md): a Move's `jumping` flag
    // rising asks for one, and the server takes it only for a body that
    // could jump: alive, on foot, standing on its footing (not in the air, not
    // swimming, not flying) and free to move (not rooted, stunned or
    // mezzed). It then rises and falls by the fall model this same tick. A
    // jump asked for when it cannot be taken is dropped, not kept for later.
    if std::mem::take(&mut conn.jump_wanted)
        && conn.hp > 0.0
        && !conn.death_processed
        && !conn.is_flying()
        && !conn.vertical.airborne
        && before.y - terrain.body_floor(before.x, before.z, before.y, DECK_EPS) <= DECK_EPS
        && float_here.is_none()
        && !buffs::is_rooted(&conn.active_buffs)
        && !buffs::is_stunned(&conn.active_buffs)
        && !buffs::is_mezzed(&conn.active_buffs)
    {
        conn.vertical = fall::jump(before.y);
        conn.is_sitting = false;
        conn.jump_taken = true;
    }
    if conn.hp <= 0.0 || conn.death_processed {
        // The dead lie on the ground where they are (the death lock holds
        // their Moves); a body killed in the air stops falling, its corpse
        // already on the ground below it. Death ends a GM's flight; the
        // client ends its own on the death screen.
        conn.vertical = fall::Vertical::default();
        conn.end_flight();
        conn.pos = terrain.support_vec(before, 0.0);
    } else if let Some(flight) = conn.flight.as_mut() {
        // GM flight (docs/design/handoff_gm_flight.md): three dimensions
        // at the flier's own speed (the boost is the direction's length),
        // untouched by speed buffs, snare or encumbrance (Minecraft's
        // Speed effect does not touch flight either). No slope rule and
        // no fall: the body is held above the server's own ground, on the
        // plate and under the ceiling, the same clamps the client's body
        // applies to itself. Nothing is counted as a slope refusal.
        let reach = flight.speed * dt;
        let (x, z) = terrain.clamp_to_plate(before.x + dir.x * reach, before.z + dir.z * reach);
        let ground = terrain.ground(x, z);
        let ceiling = crate::world::FLY_CEILING.max(ground);
        let y = (before.y + dir.y * reach).clamp(ground, ceiling);
        flight.ground_y = ground;
        conn.vertical = fall::Vertical::default();
        conn.pos = Vec3f { x, y, z };
    } else if conn.vertical.airborne {
        // In the air the body keeps its heading at its ground speed: no
        // slope under it to shrink the step or to refuse it. Ground it
        // would be under by the end of this tick is met two ways. A face
        // too steep to stand on is a wall: the body slides down it, as the
        // client's body slides off one, onto the first floor the slide
        // reaches, so it lands only on ground it can stand on (or rests
        // against the face for a tick, the fall still open). A floor
        // above the body blocks the step: the body holds its place and
        // falls on there. The plate's edge holds a falling body as it
        // holds a walking one (`Terrain::hold_to_plate`): it comes down
        // at the edge, on the map.
        let (mut x, mut z) = terrain.hold_to_plate(before, before.x + dx, before.z + dz);
        let falling_to = fall::next_height(&conn.vertical, before.y, dt);
        let met = terrain.ground(x, z);
        if met > falling_to && !fall::is_floor(terrain.gradient(x, z)) {
            (x, z) = terrain.slide_clear(x, z, falling_to, fall::floor_tan());
        }
        // Ground above the body is never where a fall takes it: a floor
        // above it blocks the step, and so does a slide that found nowhere
        // lower to go. In a fold between two faces the slide is passed from
        // one wall to the other and ends up one of them, higher than the
        // body the faster it fell (the walk soak's first find, 2026-11-30:
        // a falling body could be set down metres above where it was).
        if terrain.ground(x, z) > before.y {
            (x, z) = (before.x, before.z);
        }
        // What stands on the ground is a column of any height
        // (world/obstacles.rs): a falling body is turned aside by it as a
        // walking one is, so it comes down beside a trunk or a house and
        // never inside one. Turned onto ground above it, it holds its place.
        // What it would step over from the floor under it is no wall to it.
        let under = terrain.body_floor(before.x, before.z, before.y, DECK_EPS);
        let air = Span::over_floor(before.y, under);
        let walked = obstacles.resolve_at(P2::of(before), P2::new(x, z), BODY_RADIUS, air);
        if walked.deflected {
            (x, z) = if terrain.ground(walked.x, walked.z) > before.y {
                (before.x, before.z)
            } else {
                (walked.x, walked.z)
            };
        }
        // A slide down a face or a turn round a trunk that would carry
        // the body past the plate's edge ends at the edge, or where the
        // body is when the ground at the edge stands above it, or when a
        // solid stands there (the point at the edge is one no step was
        // taken to, so nothing has asked the solids about it; the walk
        // soak's second find: a body turned past the edge by a rock was
        // set down at the edge inside the rock).
        if terrain.leaves_plate(before, x, z) {
            let (hx, hz) = terrain.hold_to_plate(before, x, z);
            let into_a_solid = obstacles.is_free_at(P2::of(before), BODY_RADIUS, air)
                && !obstacles.is_free_at(P2::new(hx, hz), BODY_RADIUS, air);
            (x, z) = if terrain.ground(hx, hz) > before.y || into_a_solid {
                (before.x, before.z)
            } else {
                (hx, hz)
            };
        }
        let to = come_to(terrain, conn.vertical, before, (x, z), air.up, dt);
        conn.pos = to.pos;
        conn.vertical = to.vertical;
        conn.swimming = to.afloat;
        if let Some(landing) = to.landing {
            land(&mut *server, client_id, conn, landing, now);
        }
        let Vec3f { x, y, z } = conn.pos;
        // A body that came down on the bed of water too shallow to catch it
        // (swimming depth, under `CUSHION_DEPTH`) is in the water from this
        // tick and not the next: its head may be under, and the breath step
        // reads the flag (the walk soak's find, 2026-12-01).
        if !conn.vertical.airborne && terrain.float_height(x, z).is_some_and(|float| y <= float) {
            conn.swimming = true;
        }
    } else if let Some(float_here) = float_here {
        // Swimming (the client repo's docs/design/water_and_swimming.md,
        // slice 1). The body is carried in three dimensions, as a flier is,
        // at a share of its run speed (so a snare or a heavy pack slows it):
        // anywhere between the bed and the floating height, never above the
        // one or under the other, whatever vertical the client sent. No
        // gravity acts and nothing is climbed. What stands in the water is a
        // column, as on land, and the plate's edge holds a swimmer too.
        conn.swimming = true;
        conn.vertical = fall::Vertical::default();
        let skill = conn.utility_skills.get("swimming").copied().unwrap_or(0);
        let reach = run_speed(conn) * water::swim_speed_share(skill) * dt;
        let from_y = before.y.min(float_here);
        // A swimmer under a deck rises no further than its head allows.
        let from = Vec3f {
            y: from_y,
            ..before
        };
        let want_y = terrain.rise_to(from, from_y + dir.y * reach);
        // A river's current carries the body as well as its own stroke
        // (docs/design/rivers_and_currents.md), whatever its player sends or
        // whether its player is there at all; the step it makes goes through
        // the plate's edge, the solids and the slope rule below like the
        // stroke does.
        let (drift_x, drift_z) = {
            let (cx, cz) = terrain.current(before.x, before.z);
            (cx * dt, cz * dt)
        };
        let (mut x, mut z) = terrain.hold_to_plate(
            before,
            before.x + dir.x * reach + drift_x,
            before.z + dir.z * reach + drift_z,
        );
        // A swimmer steps up onto nothing (a solid it meets is a wall), and
        // passes under a deck whose underside is over its head.
        let walked = obstacles.resolve_at(
            P2::of(before),
            P2::new(x, z),
            BODY_RADIUS,
            Span::in_air(before.y),
        );
        if walked.deflected {
            (x, z) = if terrain.leaves_plate(before, walked.x, walked.z) {
                (before.x, before.z)
            } else {
                (walked.x, walked.z)
            };
        }
        // Held where it is, the body still rises and dives. Its bed is the
        // ground, or a standable top under it (the content keeps tops out of
        // the water, and this keeps a diver out of one if a top ever is).
        let stay = Vec3f {
            x: before.x,
            y: want_y.clamp(terrain.support(before.x, before.z, from_y, 0.0), float_here),
            z: before.z,
        };
        let ground = terrain.ground(x, z);
        let onto = Vec3f { x, y: ground, z };
        // Ground standing above the body there (a bank, the bed rising in
        // front of a diver) is climbed as any ground is, by the slope rule,
        // or not at all: a face is a wall in the water as out of it.
        // Nor does it come up a bank with its head into what hangs over it.
        let blocked = ground > from_y + SWIM_RISE_SLACK && !terrain.slope_ok(before, onto)
            || terrain.head_meets_underside(before, onto);
        match terrain.float_height(x, z) {
            _ if blocked => conn.pos = stay,
            Some(float_there) => {
                // Nor where it swims to.
                let want_y = terrain.rise_to(Vec3f { x, y: from_y, z }, want_y);
                conn.pos = Vec3f {
                    x,
                    y: want_y.clamp(
                        terrain.support(x, z, from_y, 0.0).min(float_there),
                        float_there,
                    ),
                    z,
                };
            }
            None => {
                // Out of swimming depth: shallows or a bank. The body stands
                // on the ground there, or, where the ground past the water
                // lies lower than the body rides, it has left the water over
                // an edge and falls like anyone (fall.rs).
                let (y, landing) = fall::vertical_step(
                    &mut conn.vertical,
                    from_y,
                    ground,
                    fall::is_floor(terrain.gradient(x, z)),
                    before.xz_distance_to(onto),
                    dt,
                );
                conn.swimming = false;
                conn.pos = Vec3f { x, y, z };
                if let Some(landing) = landing {
                    land(&mut *server, client_id, conn, landing, now);
                }
            }
        }
        // Swimming that moved the body is what teaches it to swim: the
        // breath step rolls the skill once enough seconds have gone by. Only
        // the body's own stroke counts: what a current carries it is not
        // swimming (an idle body drifting down a river would otherwise be a
        // skill farm).
        let (dx, dy, dz) = (
            conn.pos.x - before.x - drift_x,
            conn.pos.y - from_y,
            conn.pos.z - before.z - drift_z,
        );
        let stroke = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt() * reach;
        if stroke > SWAM_M && (dx * dx + dy * dy + dz * dz).sqrt() > SWAM_M {
            conn.swim_train_secs += dt;
        }
    } else {
        // The step as the client's body takes it (the height model):
        // shorter up a slope, refused up a face too steep to climb. A
        // refusal is counted for the `world health` line: on flat ground
        // none can happen, so a count there is a modified client or a
        // ground the two sides disagree on; on hills a key held into a
        // cliff counts too (a Move carries the input, not what the body
        // managed). Then the ground under the new XZ: the body follows it
        // down as far as its own floor snap reaches, onto a floor only;
        // past that, or onto a face it cannot stand on, it has left the
        // ground and begins to fall (fall.rs). A standing player is held
        // the same way, so a teleport or a load never leaves one in the
        // air.
        let step = terrain.foot_step(before, dx, dz);
        if step.refused {
            tick_health.record_slope_refusal();
        }
        // Then what stands on the ground (world/obstacles.rs): the step
        // the terrain allowed is turned aside or stopped by a trunk, a
        // rock or a wall, the body sliding along it as the client's does.
        // Only what meets the body's own span is in its way
        // (docs/design/standing_on_scenery.md): a deck it walks under, a
        // step it steps onto, a rock below the deck it stands on are not.
        // The server takes the step itself, so a client that ignores its
        // own obstacles is held at the server's. A step turned onto a face
        // the slope rule forbids is not taken (a rock at a cliff's foot
        // must not push a body up the cliff). A standing body is asked
        // too: one found inside a solid (the scenery changed under it) is
        // put out at the nearest free point, slope rule or not, since
        // that is a placement and not a step (but never up more than a step:
        // `Obstacles::way_out`). Nor is a step turned past
        // the plate's edge taken (the step itself was already held there,
        // `Terrain::player_step`); a body put out of a solid at the edge
        // is put out on the plate.
        let span = Span::on_foot(before.y);
        let free = obstacles.is_free_at(P2::of(before), BODY_RADIUS, span);
        let mut to = step.pos;
        let walked = obstacles.resolve_at(P2::of(before), P2::of(step.pos), BODY_RADIUS, span);
        if walked.deflected {
            let off_the_plate = terrain.leaves_plate(before, walked.x, walked.z);
            let (ax, az) = terrain.hold_to_plate(before, walked.x, walked.z);
            let aside = Vec3f {
                x: ax,
                y: before.y,
                z: az,
            };
            let still = walked.x == before.x && walked.z == before.z;
            to = if free && (off_the_plate || !terrain.foot_step_ok(before, aside)) {
                standing(terrain, before)
            } else if !free && (still || terrain.ground(ax, az) > before.y + STEP_UP) {
                // The search for a way out costs up to its allowance
                // (`CLIMB_WALK`). Where it gave the body back the place it
                // stood at, the same search from there finds the same until
                // a door moves, and is not made again: a body nothing freed
                // was searched for on every tick for as long as it stood
                // there, 3 ms of each for a GM who had ended a flight in a
                // rock at the plate's edge (the fuzzer, 2026-12-24).
                let asked = (before.x, before.y, before.z, obstacles.door_moves());
                if conn.no_way_out == Some(asked) {
                    before
                } else {
                    let out = obstacles.way_out(terrain, before);
                    let stays = (out.x, out.y, out.z) == (before.x, before.y, before.z);
                    conn.no_way_out = stays.then_some(asked);
                    out
                }
            } else {
                terrain.body_footing(before, aside)
            };
        }
        // Nor does a step up a slope or onto a top under a deck put the
        // head into the deck's underside: the body stays where it was (one
        // found inside a solid is put out, a placement, whatever it meets).
        if free && terrain.head_meets_underside(before, to) {
            to = standing(terrain, before);
        }
        // A standable top is a floor whatever the ground under it.
        let on_a_top = terrain.on_a_top(to);
        let (y, landing) = fall::vertical_step(
            &mut conn.vertical,
            before.y,
            to.y,
            on_a_top || fall::is_floor(terrain.gradient(to.x, to.z)),
            before.xz_distance_to(to),
            dt,
        );
        conn.pos = Vec3f {
            x: to.x,
            y,
            z: to.z,
        };
        if let Some(landing) = landing {
            land(&mut *server, client_id, conn, landing, now);
        }
        // Walking down a bank into swimming depth (world/water.rs): where
        // the bed the step followed lies under the floating height, the body
        // is afloat at that height and not on the bed, whatever the step's
        // length took it down to, or as near it as a deck over it lets its head.
        // (A body that stepped off a height over the water is in the air above
        // the floating height, and falls to it.)
        if let Some(float) = terrain.float_height(to.x, to.z) {
            if conn.pos.y <= float {
                conn.pos.y = terrain.rise_to(conn.pos, float);
                conn.vertical = fall::Vertical::default();
                conn.swimming = true;
            }
        }
    }
}

/// One tick of one body through the real step, for the walk soak and fuzz
/// entry (world/fuzzing.rs), which cannot build a `WorldState`. Returns
/// whether the slope rule refused the step.
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) fn run_body_step(
    server: &mut RenetServer,
    client_id: ClientId,
    conn: &mut PerConnection,
    terrain: &crate::world::terrain::Terrain,
    now: Instant,
    dt: f32,
) -> bool {
    let mut tick_health = crate::world::health::TickHealth::default();
    move_body(
        server,
        client_id,
        conn,
        terrain,
        &mut tick_health,
        now,
        dt,
        &[client_id],
    );
    tick_health.take_report().slope_refusals > 0
}

pub(super) fn run_movement(
    world: &mut WorldState,
    q: &mut Intents,
    now: Instant,
    dt: f32,
    in_world_recipients_now: &[ClientId],
) {
    let WorldState {
        server,
        connections,
        aoi,
        enemies,
        loot_bags,
        corpses,
        terrain,
        tick_health,
        vehicles,
        ..
    } = world;
    // 5. Integrate movement intent exactly once per tick. The Move
    //    handler stores the latest direction on the connection; we
    //    advance position here so the rate is bound to wall-clock
    //    ticks rather than client message arrival rate. Stale-move
    //    threshold: if no Move has arrived in STALE_MOVE_THRESHOLD,
    //    integrate zero — protects against a crashed client visually
    //    running forward until the heartbeat timeout.
    // dt was computed above for the AI tick; reuse.
    //
    // Track 7: collect (client_id, old_cell, new_cell) for any player
    // who crosses a cell boundary this tick. Applied to `aoi` and
    // fanned as EntitySpawn/Despawn AFTER the loop so we don't hold
    // a mutable borrow on `connections` while also needing it for
    // the fan-out reads.
    let mut cell_changes: Vec<(ClientId, (i32, i32), (i32, i32))> = Vec::new();
    // (Only bodies in the world: one that has connected and not entered is
    // where it was saved until it does, whatever its client sends.)
    for (client_id, conn) in connections
        .iter_mut()
        .filter(|(_, c)| c.ready && c.in_world)
    {
        move_body(
            &mut *server,
            *client_id,
            conn,
            terrain,
            tick_health,
            now,
            dt,
            in_world_recipients_now,
        );

        // Track 7: detect cell boundary crossing. A body aboard a vehicle
        // is filed under the vehicle's position, so the vehicle and everyone
        // aboard it change cell in the same tick.
        let filed_at = conn.aoi_pos();
        let new_cell = aoi::cell_for(filed_at.x, filed_at.z);
        if new_cell != conn.aoi_cell {
            cell_changes.push((*client_id, conn.aoi_cell, new_cell));
            conn.aoi_cell = new_cell;
        }
    }

    // 5b. Track 7 — AOI cell-change fan-out. For each player who
    //     crossed a cell boundary, update the grid and fan
    //     EntitySpawn to newly-visible peers (both directions) and
    //     EntityDespawn to peers who left the neighbourhood.
    for (mover_id, old_cell, new_cell) in &cell_changes {
        let mover_entity = connections
            .get(mover_id)
            .map(|c| c.char_id as u64)
            .unwrap_or(0);
        if mover_entity == 0 {
            continue;
        }
        let (gained_cells, lost_cells) = aoi.update(mover_entity, *old_cell, *new_cell);

        // Vehicles first (they are not in the grid: each carries its cell):
        // one that came into view is spawned, with who is aboard it, before
        // anyone aboard it is, and one that left view is despawned.
        super::vehicles::show_vehicles_at_crossing(
            &mut *server,
            &*connections,
            &*vehicles,
            *mover_id,
            &gained_cells,
            &lost_cells,
        );

        // Newly visible — entities in cells that entered our neighbourhood.
        let newly_visible = aoi.entities_in_cells(gained_cells.iter());
        for &peer_entity in &newly_visible {
            if peer_entity == mover_entity {
                continue;
            }
            // Enemies and pets are looked up first and dispatched by
            // kind rather than by id partition: the partitions stack
            // (player < ENEMY_ID_BASE < bag/corpse < PET_ID_BASE), and a
            // partition test in the wrong order once sent pets into the
            // bag arm, where they matched nothing and were skipped, so a
            // player walking into view of an existing pet never saw it.
            // An enemy or pet id with no live entry has already been
            // cleaned up and matches no arm.
            if let Some(entity) = enemies.get(&peer_entity) {
                // The mover's own pet is skipped: they have had it all
                // along (`pet_owner_cid`).
                if entity.is_alive() && pet_owner_cid(entity) != Some(*mover_id) {
                    handlers::fan_out_entity_spawn(
                        &mut *server,
                        std::slice::from_ref(mover_id),
                        entity,
                    );
                }
            } else if IdKind::of(peer_entity) == IdKind::Bag {
                // Loot bag OR corpse — they share the id partition (corpses
                // mint from mint_bag_id). Seed the mover with whichever it is.
                if let Some(bag) = loot_bags.get(&peer_entity) {
                    handlers::fan_out_loot_bag_spawn(
                        &mut *server,
                        std::slice::from_ref(mover_id),
                        bag,
                    );
                } else if let Some(corpse) = corpses.get(&peer_entity) {
                    handlers::fan_out_corpse_spawn(
                        &mut *server,
                        std::slice::from_ref(mover_id),
                        corpse,
                    );
                    // Slice 2 — if the approaching player owns this corpse,
                    // privately seed its contents so they can loot it.
                    if corpse.owner_char == *mover_id as i64 {
                        handlers::send_corpse_contents(&mut *server, *mover_id, corpse);
                    }
                }
            } else if IdKind::of(peer_entity) == IdKind::Player {
                // Player — mutual EntitySpawn.
                let peer_id = peer_entity as ClientId;
                // Mover → peer: peer can now see the mover
                if let Some(mover_conn) = connections.get(mover_id) {
                    if mover_conn.in_world {
                        handlers::send_entity_spawn(&mut *server, peer_id, mover_conn);
                        handlers::fan_out_resources(
                            &mut *server,
                            std::slice::from_ref(&peer_id),
                            mover_conn,
                        );
                        handlers::fan_out_buff_snapshot(
                            &mut *server,
                            std::slice::from_ref(&peer_id),
                            mover_conn,
                        );
                    }
                }
                // Peer → mover: mover can now see the peer
                if let Some(peer_conn) = connections.get(&peer_id) {
                    if peer_conn.in_world {
                        handlers::send_entity_spawn(&mut *server, *mover_id, peer_conn);
                        handlers::fan_out_resources(
                            &mut *server,
                            std::slice::from_ref(mover_id),
                            peer_conn,
                        );
                        handlers::fan_out_buff_snapshot(
                            &mut *server,
                            std::slice::from_ref(mover_id),
                            peer_conn,
                        );
                    }
                }
            }
        }

        // No longer visible — entities in cells that left our neighbourhood.
        let no_longer_visible = aoi.entities_in_cells(lost_cells.iter());
        for &peer_entity in &no_longer_visible {
            if peer_entity == mover_entity {
                continue;
            }
            if IdKind::of(peer_entity) != IdKind::Player {
                // Enemy, pet or bag — just tell the mover it's gone. Not
                // the mover's own pet: the owner always sees it
                // (`pet_owner_cid`).
                let own_pet = enemies
                    .get(&peer_entity)
                    .is_some_and(|e| pet_owner_cid(e) == Some(*mover_id));
                if !own_pet {
                    handlers::send_entity_despawn(&mut *server, *mover_id, peer_entity);
                }
            } else {
                // Player — mutual despawn.
                let peer_id = peer_entity as ClientId;
                handlers::send_entity_despawn(&mut *server, peer_id, mover_entity);
                handlers::send_entity_despawn(&mut *server, *mover_id, peer_entity);
            }
        }
    }

    // 5c. The jump relay: one PlayerJumped for each jump the step above
    //     took (never one it turned down), at most one per jumper per
    //     JUMP_RELAY_MIN_INTERVAL, to the in-world players who can see the
    //     jumper (the AOI view, the same audience as the jumper's Position
    //     fan; a jump is seen, not heard: the user's "jump check" on someone
    //     far off, 2026-10-29), never to the jumper. The cue starts peers'
    //     jump animation; the arc itself reaches them in the Positions. Run
    //     after 5b, so the view is the jumper's cell as of this tick.
    let jumpers: Vec<(ClientId, u64, (i32, i32))> = connections
        .iter_mut()
        .filter(|(id, c)| c.ready && !q.to_disconnect.contains(id))
        .filter_map(|(id, c)| {
            c.take_jump_relay(now)
                .then_some((*id, c.char_id as u64, c.aoi_cell))
        })
        .collect();
    for (jumper_id, jumper_entity, cell) in jumpers {
        let visible = aoi.entities_visible_from(cell);
        let recipients: Vec<ClientId> = connections
            .iter()
            .filter(|(id, c)| **id != jumper_id && c.in_world && visible.contains(id))
            .map(|(id, _)| *id)
            .collect();
        handlers::fan_out_player_jumped(&mut *server, &recipients, jumper_entity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::obstacles::{Obstacles, Prism, BODY_HEIGHT};
    use crate::world::terrain::Terrain;
    use std::sync::Arc;

    const CLIENT: ClientId = 1;

    /// A living body in the world at `pos`, falling at `vy` from `from_y`.
    fn faller(pos: Vec3f, vy: f32, from_y: f32) -> (RenetServer, PerConnection) {
        let mut server = RenetServer::new(crate::world::connection_config());
        server.add_connection(CLIENT);
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), Instant::now());
        conn.ready = true;
        conn.in_world = true;
        conn.pos = pos;
        conn.vertical = fall::Vertical {
            airborne: true,
            vy,
            from_y,
            harmless: false,
        };
        (server, conn)
    }

    fn tick(server: &mut RenetServer, conn: &mut PerConnection, terrain: &Terrain, now: Instant) {
        run_body_step(server, CLIENT, conn, terrain, now, TICK_DT.as_secs_f32());
    }

    /// The walk soak's first find (2026-11-30). A fold between two faces: a
    /// wall of 66 degrees down to a line at 2 m, a wall of 56 degrees up from
    /// it, and no floor anywhere. A body falling fast onto the steeper wall
    /// near the line would be under the fold's bottom by the tick's end, so
    /// the slide has nowhere lower to take it: each wall passes it to the
    /// other, and it ended 0.8 m up the steeper one, 1.4 m above where it had
    /// been. A fall never takes a body upward: it keeps its place, rests
    /// against the wall and slides to the bottom of the fold, the fall still
    /// the one that began.
    #[test]
    fn a_body_falling_into_a_fold_between_two_faces_is_never_carried_up() {
        #[rustfmt::skip]
        let heights = vec![
            6.5, 6.5, 6.5,
            2.0, 2.0, 2.0,
            5.0, 5.0, 5.0,
        ];
        let terrain = Terrain::from_heights(2, 2.0, [0.0; 3], 0.0, heights).unwrap();
        let start = Vec3f {
            x: 0.3,
            y: 2.35,
            z: -0.1,
        };
        assert!(terrain.ground(start.x, start.z) < start.y);
        let (mut server, mut conn) = faller(start, -30.0, 40.0);
        let began = Instant::now();
        let mut y = start.y;
        for n in 0..120u32 {
            tick(&mut server, &mut conn, &terrain, began + TICK_DT * n);
            assert!(
                conn.pos.y <= y + 1e-4,
                "tick {n}: the fall carried the body up from {y} to {:?}",
                conn.pos
            );
            assert!(conn.pos.y >= terrain.ground(conn.pos.x, conn.pos.z) - 1e-3);
            y = conn.pos.y;
        }
        // No floor to land on: it lies in the bottom of the fold, the fall open.
        assert!(
            y < 2.2,
            "it never slid to the bottom of the fold: {:?}",
            conn.pos
        );
        assert!(conn.vertical.airborne && conn.vertical.from_y == 40.0);
        assert_eq!(
            conn.hp, conn.max_hp,
            "nothing is charged until a floor is reached"
        );
    }

    /// The walk soak's second find (2026-11-30), in the plate's edge hold of
    /// the same day. A column stands 0.7 m inside the plate's north edge. A
    /// body falling along the edge is turned round the column, outward, past
    /// the edge; the hold then set it down at the edge, a point no step had
    /// been taken to, inside the column. A turn past the edge is not taken, in
    /// the air as on foot: the body stops at the column.
    #[test]
    fn a_falling_body_turned_past_the_edge_by_a_solid_is_not_set_down_inside_it() {
        // Taller than the fall, so the body is beside it and never over it.
        let column = Prism::round(0.0, 9.3, 0.5, 8, 0.0, 12.0);
        let obstacles = Obstacles::from_prisms(&[column]).unwrap();
        let terrain = Terrain::flat(4, 5.0, 0.0).with_obstacles(Arc::new(obstacles));
        let start = Vec3f {
            x: -2.0,
            y: 6.0,
            z: 10.0,
        };
        assert!(terrain.on_plate(start.x, start.z) && !terrain.on_plate(start.x, 10.01));
        let (mut server, mut conn) = faller(start, 0.0, 6.0);
        let began = Instant::now();
        let mut furthest = start.x;
        for n in 0..12u32 {
            let now = began + TICK_DT * n;
            // East along the edge, as a held key keeps saying.
            conn.latest_direction = Vec3f {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            };
            conn.last_move_received = Some(now);
            tick(&mut server, &mut conn, &terrain, now);
            assert!(
                terrain.on_plate(conn.pos.x, conn.pos.z),
                "tick {n}: off the plate at {:?}",
                conn.pos
            );
            assert!(
                terrain.obstacles().is_free(P2::of(conn.pos), BODY_RADIUS),
                "tick {n}: set down inside the column at {:?}",
                conn.pos
            );
            furthest = furthest.max(conn.pos.x);
        }
        assert!(
            conn.vertical.airborne,
            "the test is about a body in the air"
        );
        // It ran up to the column and was held there: the column's own reach
        // (its radius and the body's) begins 0.57 m short of its middle.
        assert!(
            (-1.0..-0.5).contains(&furthest),
            "the body stopped at x {furthest}, not at the column"
        );
    }

    // --- Swimming (world/water.rs) ---------------------------------------------

    /// A lake in a 20 m plate of 2 m cells, the same along z. From the west: dry
    /// ground at 10 m, a bank falling 37 then 45 degrees, a bed at 4 m, and at
    /// the east a face of 76 degrees rising from the bed to 12 m. The water's
    /// level is 9 m, so a floating body rides at 7.7 m and the water is
    /// swimming depth from about x = -3.7 to about x = 6.9.
    fn lake() -> Terrain {
        let profile = [10.0, 10.0, 9.5, 8.0, 6.0, 4.0, 4.0, 4.0, 4.0, 12.0, 12.0];
        let mut heights = Vec::with_capacity(11 * 11);
        for _ in 0..11 {
            heights.extend_from_slice(&profile);
        }
        let waters = water::Waters::new(vec![water::Water {
            name: "the test lake".into(),
            center: [0.0, 0.0],
            level: LAKE_LEVEL,
            radius: 10.0,
        }])
        .unwrap();
        Terrain::from_heights(10, 2.0, [0.0; 3], 0.0, heights)
            .unwrap()
            .with_waters(Arc::new(waters))
    }
    const LAKE_LEVEL: f32 = 9.0;
    const LAKE_FLOAT: f32 = LAKE_LEVEL - water::FLOAT_DRAFT;

    /// A living body standing at (x, 0) on the lake's ground.
    fn body_at(terrain: &Terrain, x: f32) -> (RenetServer, PerConnection) {
        let mut server = RenetServer::new(crate::world::connection_config());
        server.add_connection(CLIENT);
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), Instant::now());
        conn.ready = true;
        conn.in_world = true;
        conn.pos = Vec3f {
            x,
            y: terrain.ground(x, 0.0),
            z: 0.0,
        };
        (server, conn)
    }

    /// `ticks` ticks of the body heading `dir`, checking on every one that it
    /// is never under the ground and never above the floating height while
    /// in the water. Returns the instant after the last.
    fn swim(
        server: &mut RenetServer,
        conn: &mut PerConnection,
        terrain: &Terrain,
        dir: Vec3f,
        ticks: u32,
        from: Instant,
    ) -> Instant {
        let mut now = from;
        for n in 0..ticks {
            now += TICK_DT;
            conn.latest_direction = dir;
            conn.last_move_received = Some(now);
            tick(server, conn, terrain, now);
            let ground = terrain.ground(conn.pos.x, conn.pos.z);
            assert!(
                conn.pos.y >= ground - 1e-3,
                "tick {n}: under the ground at {:?} (ground {ground})",
                conn.pos
            );
            if conn.swimming {
                assert!(
                    conn.pos.y <= LAKE_FLOAT + 1e-3,
                    "tick {n}: a swimmer above the floating height: {:?}",
                    conn.pos
                );
            }
        }
        now
    }

    /// Nobody swims off the plate (docs/design/coast_and_ocean.md, the
    /// exploit lens's first row). The Sundered Bay reaches the plate's south
    /// and west edges on purpose; the plate's hold keeps every body on it,
    /// swimming as walking. From points all along the open sea's stretch of
    /// the edge, on it and a little inside, swimmers head straight out and 45
    /// degrees either side, level and diving, for 25 seconds through the real
    /// movement step on the compiled ground: every one stays on the plate,
    /// over the mesh, never under the ground.
    #[test]
    fn nobody_swims_off_the_plate() {
        let terrain = crate::world::terrain::compiled();
        let half = terrain.grid_size() as f32 * terrain.cell_size() * 0.5;
        // The open sea's stretch of the edge, world coordinates (map z is
        // world -z): the south edge (world z = +half) west of x = -720, and
        // the west edge south of map z = -1650.
        let mut starts = Vec::new();
        let mut along = -half;
        while along <= -720.0 {
            starts.push((along, half, 0.0f32, 1.0f32));
            along += 40.0;
        }
        let mut along = 1650.0;
        while along <= half {
            starts.push((-half, along, -1.0, 0.0));
            along += 40.0;
        }
        let mut swimmers = 0usize;
        let mut bad = Vec::new();
        for (x, z, ox, oz) in starts {
            for inset in [0.3f32, 3.0, 25.0] {
                let (sx, sz) = (x - ox * inset, z - oz * inset);
                let Some(float) = terrain.float_height(sx, sz) else {
                    bad.push(format!("no swimming depth at the edge at ({sx}, {sz})"));
                    continue;
                };
                for turn in [-45f32, 0.0, 45.0] {
                    for dive in [0.0f32, -0.5] {
                        swimmers += 1;
                        let (sin, cos) = turn.to_radians().sin_cos();
                        let dir = Vec3f {
                            x: ox * cos - oz * sin,
                            y: dive,
                            z: ox * sin + oz * cos,
                        };
                        let (mut server, mut conn) = body_at(terrain, 0.0);
                        conn.pos = Vec3f {
                            x: sx,
                            y: float,
                            z: sz,
                        };
                        conn.swimming = true;
                        let mut now = Instant::now();
                        for n in 0..500 {
                            now += TICK_DT;
                            conn.latest_direction = dir;
                            conn.last_move_received = Some(now);
                            tick(&mut server, &mut conn, terrain, now);
                            let p = conn.pos;
                            let off = !terrain.on_plate(p.x, p.z)
                                || terrain.mesh_height(p.x, p.z).is_none();
                            if off || p.y < terrain.ground(p.x, p.z) - 1e-3 {
                                if bad.len() < 8 {
                                    bad.push(format!(
                                        "a swimmer from ({sx:.1}, {sz:.1}), {turn} degrees off outward, \
                                         diving {dive}, was at ({:.2}, {:.2}, {:.2}) on tick {n}",
                                        p.x, p.y, p.z
                                    ));
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
        assert!(
            swimmers > 500,
            "only {swimmers} swimmers: is the sea at the edge?"
        );
        assert!(bad.is_empty(), "swimmers off the plate: {bad:#?}");
    }

    const EAST: Vec3f = Vec3f {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    };
    const WEST: Vec3f = Vec3f {
        x: -1.0,
        y: 0.0,
        z: 0.0,
    };
    const UP: Vec3f = Vec3f {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    };
    const DOWN: Vec3f = Vec3f {
        x: 0.0,
        y: -1.0,
        z: 0.0,
    };

    /// Walking into the lake: the body wades the shallows on the bed at its
    /// run speed, then floats where the water is deeper than its draft, at
    /// the floating height and at the swimmer's share of that speed, however
    /// far the bed drops under it. Swum on into the face at the far side it
    /// is held in the water there: a cliff is a wall from the water too.
    #[test]
    fn a_walker_wades_then_floats_and_a_face_holds_it_in_the_water() {
        let terrain = lake();
        let (mut server, mut conn) = body_at(&terrain, -9.5);
        let start = Instant::now();
        // One tick on dry, level ground: the run speed.
        let now = swim(&mut server, &mut conn, &terrain, EAST, 1, start);
        let run_step = conn.pos.x + 9.5;
        assert!(run_step > 0.2 && !conn.swimming, "{run_step}");
        // Into the shallows: still walking the bed.
        let mut now = now;
        while conn.pos.x < -4.5 {
            now = swim(&mut server, &mut conn, &terrain, EAST, 1, now);
        }
        assert!(!conn.swimming, "0.6 m of water is waded: {:?}", conn.pos);
        assert!((conn.pos.y - terrain.ground(conn.pos.x, 0.0)).abs() < 1e-3);
        // On to the middle: afloat.
        while conn.pos.x < 0.0 {
            now = swim(&mut server, &mut conn, &terrain, EAST, 1, now);
        }
        assert!(conn.swimming, "{:?}", conn.pos);
        assert!(
            (conn.pos.y - LAKE_FLOAT).abs() < 1e-3,
            "afloat at the floating height, the bed 3.7 m below: {:?}",
            conn.pos
        );
        let x0 = conn.pos.x;
        now = swim(&mut server, &mut conn, &terrain, EAST, 1, now);
        let swim_step = conn.pos.x - x0;
        assert!(
            (swim_step - run_step * water::SWIM_SPEED_SHARE).abs() < 1e-4,
            "a swimmer moves at {} of its run speed: {swim_step} of {run_step}",
            water::SWIM_SPEED_SHARE
        );
        // Four hundred more ticks east: 35 m of swimming at a face 7 m away.
        swim(&mut server, &mut conn, &terrain, EAST, 400, now);
        assert!(
            conn.swimming && conn.pos.x < 7.2 && (conn.pos.y - LAKE_FLOAT).abs() < 1e-3,
            "held in the water at the foot of the face: {:?}",
            conn.pos
        );
    }

    /// A swimmer dives to the bed and rises to the floating height, and
    /// neither further, however long the vertical is held. On dry ground a
    /// vertical moves nobody: only the water and a GM's flight read one.
    #[test]
    fn a_swimmer_dives_to_the_bed_and_rises_to_the_surface_and_no_further() {
        let terrain = lake();
        let (mut server, mut conn) = body_at(&terrain, 0.0);
        let start = Instant::now();
        // Placed on the bed under 5 m of water (a login there): swimming.
        let now = swim(&mut server, &mut conn, &terrain, UP, 300, start);
        assert!(conn.swimming);
        assert!((conn.pos.y - LAKE_FLOAT).abs() < 1e-3, "{:?}", conn.pos);
        let now = swim(&mut server, &mut conn, &terrain, DOWN, 300, now);
        assert!(
            (conn.pos.y - 4.0).abs() < 1e-3,
            "on the bed: {:?}",
            conn.pos
        );
        // Holding still, it neither sinks nor rises.
        let mid = swim(&mut server, &mut conn, &terrain, UP, 10, now);
        let y = conn.pos.y;
        swim(&mut server, &mut conn, &terrain, Vec3f::ZERO, 40, mid);
        assert!((conn.pos.y - y).abs() < 1e-4, "{:?}", conn.pos);

        let (mut server, mut conn) = body_at(&terrain, -9.0);
        swim(&mut server, &mut conn, &terrain, UP, 40, Instant::now());
        assert!(
            !conn.swimming && (conn.pos.y - 10.0).abs() < 1e-3 && (conn.pos.x + 9.0).abs() < 1e-3,
            "a vertical on dry ground moves nobody: {:?}",
            conn.pos
        );
    }

    /// Deep water catches a fall at no cost and the body is afloat; water
    /// shallower than the cushion catches nothing, and the fall is paid for
    /// on the bed.
    #[test]
    fn deep_water_catches_a_fall_and_shallow_water_does_not() {
        let terrain = lake();
        let drop_from = |x: f32| {
            let (server, conn) = faller(Vec3f { x, y: 30.0, z: 0.0 }, 0.0, 30.0);
            (server, conn)
        };
        // Over 5 m of water.
        let (mut server, mut conn) = drop_from(0.0);
        let mut now = Instant::now();
        for _ in 0..80 {
            now += TICK_DT;
            tick(&mut server, &mut conn, &terrain, now);
        }
        assert!(conn.swimming && !conn.vertical.airborne, "{:?}", conn.pos);
        assert!((conn.pos.y - LAKE_FLOAT).abs() < 1e-3, "{:?}", conn.pos);
        assert_eq!(conn.hp, conn.max_hp, "the water took the fall");

        // Over 1.6 m of water (the bed at 7.4 m): swimming depth, and under
        // the cushion. The fall goes on to the bed and costs its height.
        let x = -3.4;
        let bed = terrain.ground(x, 0.0);
        assert!(LAKE_LEVEL - bed > water::FLOAT_DRAFT && LAKE_LEVEL - bed < water::CUSHION_DEPTH);
        let (mut server, mut conn) = drop_from(x);
        conn.max_hp = 500.0;
        conn.hp = 500.0;
        let mut now = Instant::now();
        let mut landed_hp = None;
        for _ in 0..80 {
            now += TICK_DT;
            tick(&mut server, &mut conn, &terrain, now);
            if landed_hp.is_none() && !conn.vertical.airborne {
                landed_hp = Some(conn.hp);
                assert!(
                    (conn.pos.y - bed).abs() < 1e-3,
                    "on the bed: {:?}",
                    conn.pos
                );
            }
        }
        assert_eq!(
            landed_hp,
            Some(500.0 - fall::damage(30.0 - bed)),
            "the landing on the bed is paid in full"
        );
        assert!(conn.swimming, "and then it is in the water: {:?}", conn.pos);
    }

    /// The walk soak's finds in the water (2026-12-01). A body let go under
    /// the surface of deep water (a GM flung, or out of flight, down there)
    /// is in the water where it is. The catch used to set it at the floating
    /// height: three metres up in a tick here, thirteen in the soak's walk.
    #[test]
    fn a_body_let_go_under_deep_water_stays_at_its_depth() {
        let terrain = lake();
        // 0.7 m off the bed under 5 m of water, in the air as a fling leaves it.
        let at = Vec3f {
            x: 0.0,
            y: 4.7,
            z: 0.0,
        };
        let (mut server, mut conn) = faller(at, 0.0, 4.7);
        tick(&mut server, &mut conn, &terrain, Instant::now() + TICK_DT);
        assert!(
            conn.swimming && !conn.vertical.airborne,
            "{:?}",
            conn.vertical
        );
        assert!(
            (conn.pos.y - 4.7).abs() < 1e-3,
            "it kept its depth: {:?}",
            conn.pos
        );
        assert_eq!(conn.hp, conn.max_hp);
    }

    /// And a body that comes down on the bed of water too shallow to catch it
    /// is in the water from the tick it lands, not the next: under 1.9 m its
    /// head is under, and the breath step, which reads the flag, counts that
    /// tick.
    #[test]
    fn a_body_landed_on_a_shallow_bed_is_in_the_water_at_once() {
        let terrain = lake();
        // On the 45 degree bank, where the bed is at 7.1 m.
        let x = -3.1;
        let bed = terrain.ground(x, 0.0);
        let depth = LAKE_LEVEL - bed;
        assert!(
            depth > water::FLOAT_DRAFT + water::HEAD_UNDER && depth < water::CUSHION_DEPTH,
            "{depth}"
        );
        let from = Vec3f {
            x,
            y: bed + 0.5,
            z: 0.0,
        };
        let (mut server, mut conn) = faller(from, 0.0, from.y);
        let mut now = Instant::now();
        let mut landed = false;
        for _ in 0..20 {
            now += TICK_DT;
            tick(&mut server, &mut conn, &terrain, now);
            if !conn.vertical.airborne {
                landed = true;
                break;
            }
        }
        assert!(
            landed && (conn.pos.y - bed).abs() < 1e-3,
            "on the bed: {:?}",
            conn.pos
        );
        assert!(conn.swimming, "in the water the tick it landed");
        assert!(crate::world::tick::breath::head_under(&conn, &terrain));
    }

    /// The Swimming skill (slice 2 of the design): a swimmer with none of it
    /// moves at 40% of its run speed (Monsters and Memories' minimum), with
    /// all of it at 70%, in a straight line between; and only swimming that
    /// moves the body counts towards learning it.
    #[test]
    fn the_swimming_skill_makes_a_swimmer_faster_and_is_learned_by_moving() {
        let terrain = lake();
        let step_at = |skill: i32| {
            let (mut server, mut conn) = body_at(&terrain, 0.0);
            conn.utility_skills.insert("swimming".into(), skill);
            let now = swim(&mut server, &mut conn, &terrain, EAST, 1, Instant::now());
            assert!(conn.swimming);
            let x0 = conn.pos.x;
            swim(&mut server, &mut conn, &terrain, EAST, 1, now);
            conn.pos.x - x0
        };
        let (none, half, all) = (step_at(0), step_at(100), step_at(200));
        let run = crate::world::RUN_SPEED * TICK_DT.as_secs_f32();
        assert!(
            (none - 0.40 * run).abs() < 1e-4,
            "{none} against a run of {run}"
        );
        assert!(
            (half - 0.55 * run).abs() < 1e-4,
            "{half} against a run of {run}"
        );
        assert!(
            (all - 0.70 * run).abs() < 1e-4,
            "{all} against a run of {run}"
        );
        // Past the cap's own ceiling nothing more is gained.
        assert!((step_at(900) - all).abs() < 1e-6);

        // Two seconds of swimming east count; two seconds of treading water
        // after them do not.
        let (mut server, mut conn) = body_at(&terrain, 0.0);
        let now = swim(&mut server, &mut conn, &terrain, EAST, 40, Instant::now());
        let swum = conn.swim_train_secs;
        assert!((swum - 2.0).abs() < 0.06, "{swum}");
        let still = Vec3f {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        };
        swim(&mut server, &mut conn, &terrain, still, 40, now);
        assert_eq!(conn.swim_train_secs, swum);
    }

    // --- Rivers (docs/design/rivers_and_currents.md) ----------------------------

    /// A river down a 40 m plate of 2 m cells, the same along z: dry ground at
    /// 10 m on both sides, a shelf of 0.8 m water (waded) at x = -8 to -6, a
    /// channel with its bed at 4 m in the middle; level 9 m, 20 m wide, its
    /// current 1.2 m/s down -z, ending in a still pool at (0, -15).
    fn river() -> Terrain {
        #[rustfmt::skip]
        let profile = [
            10.0, 10.0, 10.0, 10.0, 9.6, 9.3, 8.2, 8.2, 5.0,
            4.0, 4.0, 4.0,
            5.0, 7.0, 8.5, 9.5, 10.0, 10.0, 10.0, 10.0, 10.0,
        ];
        let mut heights = Vec::with_capacity(21 * 21);
        for _ in 0..21 {
            heights.extend_from_slice(&profile);
        }
        let point = |z: f32| water::RiverPoint {
            at: [0.0, z],
            level: LAKE_LEVEL,
            speed: RIVER_SPEED,
        };
        let waters = water::Waters::new(vec![water::Water {
            name: "the test pool".into(),
            center: [0.0, -15.0],
            level: LAKE_LEVEL,
            radius: 5.0,
        }])
        .unwrap()
        .with_rivers(vec![water::River {
            name: "the test river".into(),
            width: 20.0,
            points: vec![point(30.0), point(-15.0)],
        }])
        .unwrap();
        Terrain::from_heights(20, 2.0, [0.0; 3], 0.0, heights)
            .unwrap()
            .with_waters(Arc::new(waters))
    }
    const RIVER_SPEED: f32 = 1.2;
    const NORTH: Vec3f = Vec3f {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    };
    const SOUTH: Vec3f = Vec3f {
        x: 0.0,
        y: 0.0,
        z: -1.0,
    };

    /// A swimmer mid-stream that strokes nothing is carried down the river at
    /// the current's speed, and the drift teaches it nothing (only a stroke
    /// trains the Swimming skill; an idle body drifting down a river would be
    /// a skill farm otherwise).
    #[test]
    fn a_current_carries_an_idle_swimmer_and_teaches_it_nothing() {
        let terrain = river();
        let (mut server, mut conn) = body_at(&terrain, 0.0);
        let now = swim(&mut server, &mut conn, &terrain, UP, 120, Instant::now());
        assert!(
            conn.swimming && (conn.pos.y - LAKE_FLOAT).abs() < 1e-3,
            "{:?}",
            conn.pos
        );
        let (x0, z0) = (conn.pos.x, conn.pos.z);
        let trained = conn.swim_train_secs;
        swim(&mut server, &mut conn, &terrain, Vec3f::ZERO, 40, now);
        let dz = conn.pos.z - z0;
        assert!(
            (dz + RIVER_SPEED * 2.0).abs() < 1e-3 && (conn.pos.x - x0).abs() < 1e-4,
            "carried {dz} m down the river in two seconds, not {}: {:?}",
            -RIVER_SPEED * 2.0,
            conn.pos
        );
        assert_eq!(conn.swim_train_secs, trained, "the drift trained the body");
    }

    /// A swimmer with no Swimming skill makes headway against the fastest
    /// current there may be (rule A); the best swimmer going with it is no
    /// faster than a run (rule B). Here, against 1.2 m/s at no skill.
    #[test]
    fn a_fresh_swimmer_makes_headway_and_a_master_is_no_faster_than_a_run() {
        let terrain = river();
        let (mut server, mut conn) = body_at(&terrain, 0.0);
        let now = swim(&mut server, &mut conn, &terrain, UP, 120, Instant::now());
        let z0 = conn.pos.z;
        let now = swim(&mut server, &mut conn, &terrain, NORTH, 40, now);
        let gained = conn.pos.z - z0;
        let expected = (crate::world::RUN_SPEED * water::SWIM_SPEED_SHARE - RIVER_SPEED) * 2.0;
        assert!(
            (gained - expected).abs() < 1e-3 && gained > 0.0,
            "made {gained} m of headway in two seconds, not {expected}"
        );
        conn.utility_skills
            .insert("swimming".into(), water::SWIM_SKILL_MAX);
        let z1 = conn.pos.z;
        swim(&mut server, &mut conn, &terrain, SOUTH, 1, now);
        let step = z1 - conn.pos.z;
        assert!(
            step <= crate::world::RUN_SPEED * TICK_DT.as_secs_f32() + 1e-4,
            "a master swimmer went {step} m in a tick with the current, faster than a run"
        );
    }

    /// A body wading in the river (0.8 m of water on a shelf inside its
    /// banks) is not carried: only a swimmer is.
    #[test]
    fn a_wader_in_a_river_is_not_carried() {
        let terrain = river();
        let (mut server, mut conn) = body_at(&terrain, -7.0);
        assert!(
            terrain.water_level(-7.0, 0.0).is_some() && terrain.float_height(-7.0, 0.0).is_none()
        );
        swim(
            &mut server,
            &mut conn,
            &terrain,
            Vec3f::ZERO,
            40,
            Instant::now(),
        );
        assert!(
            !conn.swimming && (conn.pos.z - 0.0).abs() < 1e-5 && (conn.pos.x + 7.0).abs() < 1e-5,
            "a wader drifted: {:?}",
            conn.pos
        );
    }

    /// A swimmer leaves the water where the bank is ground it could walk up,
    /// and is standing on it at its run speed again.
    #[test]
    fn a_swimmer_walks_out_up_a_bank() {
        let terrain = lake();
        let (mut server, mut conn) = body_at(&terrain, -1.0);
        let start = Instant::now();
        let now = swim(&mut server, &mut conn, &terrain, UP, 200, start);
        assert!(conn.swimming && (conn.pos.y - LAKE_FLOAT).abs() < 1e-3);
        let mut now = now;
        let mut ticks = 0;
        while conn.swimming || conn.pos.x > -6.0 {
            now = swim(&mut server, &mut conn, &terrain, WEST, 1, now);
            ticks += 1;
            assert!(ticks < 400, "never left the water: {:?}", conn.pos);
        }
        assert!(
            conn.pos.x > -7.0,
            "out of the water and on up the bank: {:?}",
            conn.pos
        );
        assert!((conn.pos.y - terrain.ground(conn.pos.x, 0.0)).abs() < 1e-3);
        let x0 = conn.pos.x;
        swim(&mut server, &mut conn, &terrain, WEST, 1, now);
        assert!(x0 - conn.pos.x > 0.2, "walking again: {}", x0 - conn.pos.x);
    }

    // Standing on scenery (the client repo's docs/design/standing_on_scenery.md).

    fn stand(prism: Prism) -> Prism {
        let mut p = prism;
        p.flags = crate::world::obstacles::FLAG_WALK
            | crate::world::obstacles::FLAG_SIGHT
            | crate::world::obstacles::FLAG_STAND;
        p
    }

    /// Flat ground at 0, 80 m across round the origin, with a step 0.4 m
    /// high at x 4 to 6, a block 1.0 m high at x 10 to 12, a block 1.6 m
    /// high at x 16 to 18 and a bridge whose underside is 2.5 m up at x 22
    /// to 26, each from z -3 to 3.
    fn yard() -> Terrain {
        let obstacles = Obstacles::from_prisms(&[
            stand(Prism::rect(4.0, -3.0, 6.0, 3.0, -1.0, 0.4)),
            stand(Prism::rect(10.0, -3.0, 12.0, 3.0, -1.0, 1.0)),
            stand(Prism::rect(16.0, -3.0, 18.0, 3.0, -1.0, 1.6)),
            stand(Prism::rect(22.0, -3.0, 26.0, 3.0, 2.5, 2.8)),
        ])
        .unwrap();
        Terrain::flat(8, 10.0, 0.0).with_obstacles(Arc::new(obstacles))
    }

    /// A body standing on the yard's ground at (x, 0).
    fn walker(x: f32) -> (RenetServer, PerConnection) {
        let mut server = RenetServer::new(crate::world::connection_config());
        server.add_connection(CLIENT);
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), Instant::now());
        conn.ready = true;
        conn.in_world = true;
        conn.pos = Vec3f { x, y: 0.0, z: 0.0 };
        (server, conn)
    }

    /// A body nothing frees is looked for a way out once, and again only when
    /// a door has moved. A plate 20 m across under one block that covers all
    /// of it and more, as a GM's flight ended in a rock at the plate's edge:
    /// the only free ground lies off the plate, where nobody is put, so the
    /// body is held at the edge. The search costs up to its allowance and
    /// finds the same nothing from the same spot, so the step makes it once
    /// from there, not on every tick the body stands there (it did: 3 ms of
    /// every tick, on a ground of the fuzzer's). A door that moves may have
    /// made a way, and the step looks again.
    #[test]
    fn a_body_nothing_frees_is_looked_for_once_until_a_door_moves() {
        use crate::world::obstacles::ways_out_looked_for;
        let obstacles = Obstacles::from_prisms(&[
            stand(Prism::rect(-30.0, -30.0, 30.0, 30.0, -1.0, 3.0)),
            Prism::door(40.0, 0.0, 41.1, 0.3, 0.0, 2.3),
        ])
        .unwrap();
        let terrain = Terrain::flat(2, 10.0, 0.0).with_obstacles(Arc::new(obstacles));
        let (mut server, mut conn) = walker(1.0);
        let mut now = Instant::now();
        let mut looked_in = Vec::new();
        for n in 0..30u32 {
            if n == 20 {
                assert!(terrain.obstacles().set_open(0, true), "the door opens");
            }
            now += TICK_DT;
            let before = ways_out_looked_for();
            tick(&mut server, &mut conn, &terrain, now);
            if ways_out_looked_for() != before {
                looked_in.push(n);
            }
        }
        // Held at the plate's edge, inside the block, from the first tick on.
        assert_eq!(
            (conn.pos.x, conn.pos.y, conn.pos.z),
            (10.0, 0.0, 0.0),
            "it is held at the plate's edge"
        );
        // From where it began, from the edge it was put at, and once more
        // when the door had moved.
        assert_eq!(
            looked_in,
            [0, 1, 20],
            "the ticks a way out was looked for in"
        );
    }

    /// A root, a stun and a mez hold a body from the tick they land, not from
    /// its next Move: the direction its last Move left is not walked. (It was,
    /// for as long as the client sent no Move: half a second, 2.5 m at a run,
    /// under every one of them.) Freed, with a Move still fresh, it walks.
    #[test]
    fn a_held_body_walks_nowhere_on_the_direction_it_had() {
        let terrain = Terrain::flat(8, 10.0, 0.0);
        let east = Vec3f {
            x: 1.0,
            y: 0.0,
            z: 0.0,
        };
        for effect in [
            crate::world::buffs::BuffEffect::Root,
            crate::world::buffs::BuffEffect::Stun,
            crate::world::buffs::BuffEffect::Mez,
        ] {
            let (mut server, mut conn) = walker(0.0);
            let began = Instant::now();
            // Running east, its Move a tick old.
            conn.latest_direction = east;
            conn.last_move_received = Some(began);
            tick(&mut server, &mut conn, &terrain, began);
            assert!(conn.pos.x > 0.2, "{effect:?}: it was not running");
            // The hold lands; no Move comes after it.
            conn.active_buffs.push(crate::world::buffs::ActiveBuff {
                name: "Test".to_string(),
                effect,
                remaining: 60.0,
                tick_acc: 0.0,
                applied_at: began,
            });
            let held_at = conn.pos;
            for n in 1..8u32 {
                tick(&mut server, &mut conn, &terrain, began + TICK_DT * n);
                assert!(
                    conn.pos.distance_to(held_at) < 1e-4,
                    "{effect:?}: walked to {:?} {n} ticks into it",
                    conn.pos
                );
            }
            conn.active_buffs.clear();
            tick(&mut server, &mut conn, &terrain, began + TICK_DT * 8);
            assert!(
                conn.pos.x > held_at.x + 0.2,
                "{effect:?}: freed, it stood still"
            );
        }
    }

    /// `ticks` ticks heading `dir`, a jump asked for on the first when
    /// `jump`. Returns the instant after the last and the highest the feet
    /// reached.
    fn walk_for(
        server: &mut RenetServer,
        conn: &mut PerConnection,
        terrain: &Terrain,
        dir: Vec3f,
        ticks: u32,
        jump: bool,
        from: Instant,
    ) -> (Instant, f32) {
        let mut now = from;
        let mut top = conn.pos.y;
        for n in 0..ticks {
            now += TICK_DT;
            conn.latest_direction = dir;
            conn.last_move_received = Some(now);
            if jump && n == 0 {
                conn.jump_wanted = true;
            }
            tick(server, conn, terrain, now);
            top = top.max(conn.pos.y);
        }
        (now, top)
    }

    /// Up a gentle slope and off the cliff it ends at. Now and then the last
    /// step before the edge ends a hair past it, on the cliff's face, and still
    /// higher than it began: it is taken like any other (refused, the body
    /// stood at the edge for as long as the key was held), and nobody stands
    /// there: the tick after, the body has left the ground, also when its
    /// player has let go of the key, and down it goes.
    #[test]
    fn a_body_that_comes_over_a_crest_is_off_the_ground_in_the_next_tick() {
        let heights = (0..5).flat_map(|_| [2.0f32, 3.0, 4.0, 0.0, -4.0]).collect();
        let terrain = Terrain::from_heights(4, 2.0, [0.0; 3], -10.0, heights).unwrap();
        let east = Vec3f {
            x: 1.0,
            y: 0.0,
            z: 0.0,
        };
        let mut over_the_crest = 0;
        for k in 0..200 {
            let (mut server, mut conn) = walker(0.0);
            conn.pos = terrain.ground_vec(Vec3f {
                x: -1.5 + 0.002 * k as f32,
                y: 0.0,
                z: 0.1,
            });
            let mut now = Instant::now();
            for _ in 0..12 {
                if conn.pos.x > 0.0 {
                    break;
                }
                (now, _) = walk_for(&mut server, &mut conn, &terrain, east, 1, false, now);
            }
            assert!(conn.pos.x > 0.0, "start {k}: it stands at {:?}", conn.pos);
            if conn.vertical.airborne {
                continue;
            }
            // (On the face it has come over: this once.)
            over_the_crest += 1;
            let stood = conn.pos;
            let let_go = Vec3f { x: 0.0, ..east };
            (now, _) = walk_for(&mut server, &mut conn, &terrain, let_go, 1, false, now);
            assert!(
                conn.vertical.airborne,
                "start {k}: it stands on the face at {:?}",
                conn.pos
            );
            walk_for(&mut server, &mut conn, &terrain, let_go, 10, false, now);
            assert!(
                conn.pos.y < stood.y - 1.0,
                "start {k}: it has not gone down from {stood:?}: {:?}",
                conn.pos
            );
        }
        assert!(over_the_crest > 3, "{over_the_crest}");
    }

    /// A pyramid whose four sides are faces of 65 degrees; the crests between
    /// two of them rise at 56. A creature's feet, which never slide, zigzag
    /// up such a crest step by step (the route map's flood goes down a face
    /// and never up one, `routes::make`, so it holds no ground they would
    /// only reach that way). A player's body does not: on a face it has left
    /// the ground, and down it goes. However a player heads from the foot of
    /// the crest, turning to and fro across it or not, jumping or not, the
    /// body comes no higher than a jump, and on foot no higher than one step.
    #[test]
    fn nobody_zigzags_up_the_crest_between_two_faces() {
        let heights: Vec<f32> = (0..=8i32)
            .flat_map(|iz| {
                (0..=8i32).map(move |ix| {
                    let ring = (ix - 4).abs().max((iz - 4).abs()) as f32;
                    (17.12 - 8.56 * ring).max(0.0)
                })
            })
            .collect();
        let terrain = Terrain::from_heights(8, 4.0, [0.0; 3], -20.0, heights).unwrap();
        // The crest from its foot at (8, -8) up to the top at (0, 0).
        let up = (
            -std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        );
        let (mut highest, mut walked) = (0.0f32, 0.0f32);
        for turn in 0..=18u32 {
            let angle = (turn as f32 * 5.0).to_radians();
            for period in [1u32, 2, 3, 5] {
                for jumps in [0u32, 4, 15] {
                    for start in 0..8u32 {
                        let (mut server, mut conn) = walker(0.0);
                        conn.pos = Vec3f {
                            x: 8.3 - 0.07 * start as f32,
                            y: 0.0,
                            z: -8.3 + 0.05 * start as f32,
                        };
                        let mut now = Instant::now();
                        for n in 0..160u32 {
                            let side = if (n / period) % 2 == 0 { 1.0 } else { -1.0 };
                            let (sin, cos) = (angle * side).sin_cos();
                            let dir = Vec3f {
                                x: up.0 * cos - up.1 * sin,
                                y: 0.0,
                                z: up.0 * sin + up.1 * cos,
                            };
                            let jump = jumps > 0 && n % jumps == 0;
                            (now, _) =
                                walk_for(&mut server, &mut conn, &terrain, dir, 1, jump, now);
                            highest = highest.max(conn.pos.y);
                            if jumps == 0 {
                                walked = walked.max(conn.pos.y);
                            }
                        }
                    }
                }
            }
        }
        // On foot it takes the one step that ends just over the crest, a
        // hand higher than it began, and is off the ground in the next tick.
        assert!(
            (0.05..0.5).contains(&walked),
            "on foot a body came {walked} m up the crest"
        );
        assert!(highest < 1.3, "a body got {highest} m up the crest");
    }

    /// The walk soak's find of 2026-12-10: a body jumping upstream, toward a
    /// river's rising surface, under a solid whose underside stops its head
    /// below the water's floating height, is afloat there. (Its rise had
    /// been judged against the water before the underside stopped it, so it
    /// was held for a tick in the air, its feet under the floating height of
    /// deep water.)
    #[test]
    fn a_jump_stopped_under_a_floating_height_is_afloat() {
        let point = |x: f32, level: f32| water::RiverPoint {
            at: [x, -3.0],
            level,
            speed: 0.4,
        };
        let waters = water::Waters::new(vec![water::Water {
            name: "the test pool".into(),
            center: [2.2, -3.0],
            level: -2.4,
            radius: 5.0,
        }])
        .unwrap()
        .with_rivers(vec![water::River {
            name: "the test river".into(),
            width: 30.0,
            points: vec![point(-0.2, -0.4), point(1.0, -1.4), point(2.2, -2.4)],
        }])
        .unwrap();
        let roof = Obstacles::from_prisms(&[Prism::rect(-6.0, -6.0, 6.0, 6.0, 0.0, 3.0)]).unwrap();
        let terrain = Terrain::flat(4, 4.0, -3.0)
            .with_obstacles(Arc::new(roof))
            .with_waters(Arc::new(waters));
        let at = Vec3f {
            x: 0.368,
            y: -2.0000005,
            z: -3.0,
        };
        // Above the floating height where it is, and rising.
        let float_at = |x: f32| terrain.water_level(x, -3.0).unwrap() - water::FLOAT_DRAFT;
        assert!(at.y > float_at(at.x));
        let (mut server, mut conn) = faller(at, 3.0, -2.175);
        let now = Instant::now() + TICK_DT;
        conn.latest_direction = WEST;
        conn.last_move_received = Some(now);
        tick(&mut server, &mut conn, &terrain, now);
        // Upstream, held at the roof, its feet under the floating height.
        assert!(
            conn.pos.x < at.x && conn.pos.y < float_at(conn.pos.x),
            "{:?}",
            conn.pos
        );
        assert!(
            conn.swimming && !conn.vertical.airborne,
            "not afloat: {:?} {:?}",
            conn.pos,
            conn.vertical
        );
    }

    /// The walk soak's find of 2026-12-10: walking up a ramp under a deck,
    /// the body stops where its head would meet the underside (it used to
    /// take one more step, its head a little into the deck, and a jump from
    /// there no longer saw the deck as a ceiling and rose into it).
    #[test]
    fn a_body_walking_up_under_a_deck_stops_with_its_head_under_it() {
        // A ramp rising 0.1 m a metre along x from 0 at x = -10, under a
        // deck whose underside is 2.6 m up: the head meets it where the
        // ground is 0.6, at x = -4.
        let row = [0.0, 1.0, 2.0];
        let heights: Vec<f32> = (0..3).flat_map(|_| row).collect();
        let deck = Obstacles::from_prisms(&[stand(Prism::rect(-10.0, -3.0, 10.0, 3.0, 2.6, 2.9))])
            .unwrap();
        let terrain = Terrain::from_heights(2, 10.0, [0.0; 3], -10.0, heights)
            .unwrap()
            .with_obstacles(Arc::new(deck));
        let (mut server, mut conn) = walker(-9.0);
        let (now, _) = walk_for(
            &mut server,
            &mut conn,
            &terrain,
            EAST,
            60,
            false,
            Instant::now(),
        );
        assert!(
            conn.pos.x > -4.5 && conn.pos.y + BODY_HEIGHT <= 2.6,
            "{:?}",
            conn.pos
        );
        let (_, top) = walk_for(&mut server, &mut conn, &terrain, EAST, 20, true, now);
        assert!(
            top + BODY_HEIGHT <= 2.6,
            "the jump's head reached {}",
            top + BODY_HEIGHT
        );
    }

    #[test]
    fn a_body_steps_onto_a_low_deck_and_off_it_again() {
        let terrain = yard();
        let (mut server, mut conn) = walker(2.0);
        let (now, top) = walk_for(
            &mut server,
            &mut conn,
            &terrain,
            EAST,
            12,
            false,
            Instant::now(),
        );
        assert!((4.0..6.0).contains(&conn.pos.x), "{:?}", conn.pos);
        assert_eq!(conn.pos.y, 0.4, "on the step: {:?}", conn.pos);
        assert!(!conn.vertical.airborne && top <= 0.4);
        walk_for(&mut server, &mut conn, &terrain, EAST, 12, false, now);
        assert!(
            conn.pos.x > 6.0 && conn.pos.y == 0.0 && !conn.vertical.airborne,
            "{:?}",
            conn.pos
        );
    }

    #[test]
    fn a_block_higher_than_a_step_is_a_wall_to_a_walker() {
        let terrain = yard();
        let (mut server, mut conn) = walker(8.0);
        walk_for(
            &mut server,
            &mut conn,
            &terrain,
            EAST,
            40,
            false,
            Instant::now(),
        );
        assert!(conn.pos.x <= 10.0 - BODY_RADIUS + 0.01, "{:?}", conn.pos);
        assert_eq!(conn.pos.y, 0.0);
    }

    #[test]
    fn a_body_jumps_onto_a_block_and_lands_on_it_for_nothing() {
        let terrain = yard();
        let (mut server, mut conn) = walker(9.0);
        let hp = conn.hp;
        // Up against the block and over it, then no further input: it comes
        // down where the jump carried it.
        let (now, top) = walk_for(
            &mut server,
            &mut conn,
            &terrain,
            EAST,
            9,
            true,
            Instant::now(),
        );
        let (_, rest) = walk_for(
            &mut server,
            &mut conn,
            &terrain,
            Vec3f::ZERO,
            20,
            false,
            now,
        );
        let top = top.max(rest);
        assert!((10.0..12.0).contains(&conn.pos.x), "{:?}", conn.pos);
        assert_eq!(conn.pos.y, 1.0, "on the block: {:?}", conn.pos);
        assert!(
            !conn.vertical.airborne && top > 1.1 && top < 1.3,
            "the top of the jump: {top}"
        );
        assert_eq!(conn.hp, hp, "a jump onto a block costs nothing");
    }

    #[test]
    fn no_jump_reaches_a_block_higher_than_a_jump() {
        let terrain = yard();
        let (mut server, mut conn) = walker(15.0);
        let mut now = Instant::now();
        for _ in 0..5 {
            (now, _) = walk_for(&mut server, &mut conn, &terrain, EAST, 20, true, now);
        }
        assert!(conn.pos.x < 16.0 && conn.pos.y == 0.0, "{:?}", conn.pos);
    }

    #[test]
    fn a_jump_is_taken_only_from_a_footing_and_a_fall_counts_from_its_top() {
        let terrain = yard();
        // In the air already: the jump asked for is dropped, not kept.
        let (mut server, mut conn) = faller(
            Vec3f {
                x: 30.0,
                y: 5.0,
                z: 0.0,
            },
            0.0,
            5.0,
        );
        conn.jump_wanted = true;
        tick(&mut server, &mut conn, &terrain, Instant::now());
        assert!(!conn.jump_wanted && conn.vertical.vy <= 0.0 && conn.pos.y < 5.0);
        assert!(
            !conn.jump_taken,
            "a jump turned down is not marked for the relay"
        );
        // From the ground: up at the jump's speed, the fall measured from
        // the top of the jump and not from the ground it left.
        let (mut server, mut conn) = walker(30.0);
        conn.jump_wanted = true;
        let began = Instant::now();
        let mut top = 0.0f32;
        for n in 0..10u32 {
            // The fall's height counts every height the body began a tick
            // at: the top of the jump once it is past it.
            let reached = top;
            tick(&mut server, &mut conn, &terrain, began + TICK_DT * n);
            assert_eq!(
                std::mem::take(&mut conn.jump_taken),
                n == 0,
                "tick {n}: the jump taken, and only it, is marked for the relay"
            );
            if conn.vertical.airborne {
                assert!(
                    conn.vertical.from_y >= reached - 1e-6,
                    "tick {n}: the fall is measured from {}, under the {reached} reached",
                    conn.vertical.from_y
                );
            }
            top = top.max(conn.pos.y);
        }
        assert!(top > 1.1 && top < 1.3, "{top}");
    }

    #[test]
    fn a_body_walks_under_a_bridge_and_a_jump_under_it_stops_at_its_underside() {
        let terrain = yard();
        let (mut server, mut conn) = walker(20.0);
        let (now, top) = walk_for(
            &mut server,
            &mut conn,
            &terrain,
            EAST,
            20,
            false,
            Instant::now(),
        );
        assert!(
            conn.pos.x > 24.0 && top == 0.0,
            "under the bridge: {:?}",
            conn.pos
        );
        let (_, top) = walk_for(&mut server, &mut conn, &terrain, Vec3f::ZERO, 20, true, now);
        assert!(
            top > 0.0 && top + BODY_HEIGHT <= 2.5 + 1e-4,
            "the head under the bridge: {top}"
        );
        assert_eq!(conn.pos.y, 0.0);
    }

    // A body's own width (`Terrain::body_floor`): what it does not fit down
    // beside holds it up.

    /// Two crates 0.9 m high with half a metre between them (x 10 to 11.2 and
    /// 11.7 to 12.9), and two with a metre (x 20 to 21 and 22 to 23).
    fn crates() -> Terrain {
        let crate_at = |x0: f32, x1: f32| stand(Prism::rect(x0, -1.0, x1, 1.0, -1.0, 0.9));
        let obstacles = Obstacles::from_prisms(&[
            crate_at(10.0, 11.2),
            crate_at(11.7, 12.9),
            crate_at(20.0, 21.0),
            crate_at(22.0, 23.0),
        ])
        .unwrap();
        Terrain::flat(8, 10.0, 0.0).with_obstacles(Arc::new(obstacles))
    }

    #[test]
    fn a_body_runs_level_over_a_gap_it_does_not_fit_in_and_jumps_from_it() {
        let terrain = crates();
        let (mut server, mut conn) = walker(10.5);
        conn.pos.y = 0.9;
        let mut now = Instant::now();
        for n in 0..7 {
            let from = conn.pos;
            (now, _) = walk_for(&mut server, &mut conn, &terrain, EAST, 1, false, now);
            assert!(
                conn.pos.y == 0.9
                    && !conn.vertical.airborne
                    && (conn.pos.x - from.x - 0.25).abs() < 1e-3,
                "step {n}, over the gap from 11.2 to 11.7: {from:?} to {:?}",
                conn.pos
            );
        }
        assert!(conn.pos.x > 12.0);
        // Held up where it stops over the gap, on its feet there.
        let (mut server, mut conn) = walker(11.45);
        conn.pos.y = 0.9;
        let at = conn.pos;
        let idle = Vec3f::ZERO;
        (now, _) = walk_for(&mut server, &mut conn, &terrain, idle, 10, false, now);
        assert!(conn.pos.distance_to(at) == 0.0, "{:?}", conn.pos);
        let (_, top) = walk_for(&mut server, &mut conn, &terrain, idle, 20, true, now);
        assert!(
            top > 2.0 && conn.pos.distance_to(at) == 0.0 && !conn.vertical.airborne,
            "a jump from over the gap: up to {top}, then {:?}",
            conn.pos
        );
    }

    #[test]
    fn a_body_comes_down_on_a_gap_it_does_not_fit_in_and_through_one_it_does() {
        let terrain = crates();
        for (x, lands_at) in [
            (
                11.42,
                Vec3f {
                    x: 11.42,
                    y: 0.9,
                    z: 0.0,
                },
            ),
            // Off the crate its rim is over by a push, and down to the ground.
            (
                21.2,
                Vec3f {
                    x: 21.4,
                    y: 0.0,
                    z: 0.0,
                },
            ),
        ] {
            let (mut server, mut conn) = faller(Vec3f { x, y: 6.0, z: 0.0 }, 0.0, 6.0);
            let hp = conn.hp;
            let now = Instant::now();
            for n in 0..40u32 {
                tick(&mut server, &mut conn, &terrain, now + TICK_DT * n);
                assert!(conn.pos.y >= lands_at.y);
            }
            assert!(
                conn.pos.distance_to(lands_at) < 1e-3 && !conn.vertical.airborne,
                "from over x {x}: {:?}",
                conn.pos
            );
            let cost = fall::damage(6.0 - lands_at.y);
            assert!(cost > 0.0 && conn.hp == hp - cost, "{} of {hp}", conn.hp);
        }
    }

    /// A stair of nine treads rising east, with a wall hard by the corner where
    /// its south side meets the ground (the shared fixtures' own scene,
    /// obstacles.rs `fixture_prisms`).
    fn stair_by_a_wall() -> Terrain {
        let snap = |v: f32| (v * 1000.0).round() / 1000.0;
        let mut prisms: Vec<Prism> = (0..9)
            .map(|k| {
                let (x, top) = (41.74 + 0.205 * k as f32, 0.166 * (k + 1) as f32);
                stand(Prism::rect(
                    snap(x),
                    62.1,
                    snap(x + 0.205),
                    63.0,
                    0.0,
                    snap(top),
                ))
            })
            .collect();
        prisms.push(Prism::rect(40.598, 60.2, 42.598, 62.05, 0.0, 3.0));
        Terrain::flat(20, 10.0, 0.0)
            .with_obstacles(Arc::new(Obstacles::from_prisms(&prisms).unwrap()))
    }

    /// A step takes only a footing the body rests on (`Terrain::body_footing`).
    /// Off the seventh tread by the stair's south side, close by the wall, a
    /// step that carries the body a hand's breadth clear of the stair: headed
    /// for the ground it is pushed off the corner of the tread over its feet
    /// into the wall, and has no room; a tread under its rim a foot lower
    /// would take it, and let it down in the next tick, when the treads
    /// straight ahead push it clear. It was set down there for that tick (the
    /// fuzzer's find of 2026-12-24, at a stack of crates). It leaves the
    /// ground where it steps off, and its one fall is from there.
    #[test]
    fn a_step_off_the_side_of_a_stair_by_a_wall_is_one_fall_from_where_it_was_taken() {
        let terrain = stair_by_a_wall();
        const TREAD: f32 = 1.162;
        let (mut server, mut conn) = walker(43.02);
        conn.pos = Vec3f {
            x: 43.02,
            y: TREAD,
            z: 62.16,
        };
        let hp = conn.hp;
        let mut now = Instant::now();
        let mut fell = false;
        for n in 0..30 {
            (now, _) = walk_for(&mut server, &mut conn, &terrain, SOUTH, 1, false, now);
            let at_rest = !conn.vertical.airborne;
            assert!(
                !at_rest || conn.pos.y == TREAD || conn.pos.y == 0.0,
                "tick {n}: at rest at {:?}, neither on its tread nor on the ground",
                conn.pos
            );
            if conn.vertical.airborne {
                fell = true;
                assert_eq!(
                    conn.vertical.from_y, TREAD,
                    "tick {n}: its fall began where it stepped off"
                );
            }
        }
        assert!(
            fell && !conn.vertical.airborne && conn.pos.y == 0.0 && conn.pos.z < 61.5,
            "it ends on the ground south of the stair: {:?}",
            conn.pos
        );
        assert_eq!(conn.hp, hp, "a fall of a metre costs nothing");
    }

    /// And a fall takes only a landing the body rests on
    /// (`Terrain::landing_floor`): past the side of the same stair, from
    /// several heights (so that one of them has its feet over the upper treads
    /// in the tick that carries them to the lower one), it comes down once, on
    /// the ground, and pays for the whole fall.
    #[test]
    fn a_fall_past_the_side_of_a_stair_by_a_wall_is_one_fall_to_the_ground() {
        let terrain = stair_by_a_wall();
        for tenths in 0..12u32 {
            let from_y = 5.0 + 0.1 * tenths as f32;
            let over = Vec3f {
                x: 43.02,
                y: from_y,
                z: 61.92,
            };
            let (mut server, mut conn) = faller(over, 0.0, from_y);
            let hp = conn.hp;
            let now = Instant::now();
            for n in 0..40u32 {
                tick(&mut server, &mut conn, &terrain, now + TICK_DT * n);
                assert!(
                    conn.vertical.airborne || conn.pos.y == 0.0,
                    "from {from_y}, tick {n}: at rest at {:?}",
                    conn.pos
                );
            }
            let cost = fall::damage(from_y);
            assert!(
                !conn.vertical.airborne && cost > 0.0 && conn.hp == hp - cost,
                "from {from_y}: {:?}, {} of {hp} left for a fall that costs {cost}",
                conn.pos,
                conn.hp
            );
        }
    }

    /// A body that jumped on a stair came down wedged between two treads, and
    /// the search for a buried body put it 2.5 m away, through the wall of the
    /// house (2026-12-23). A flight between two walls 0.9 m apart, a jump eight
    /// ways off each of three treads: it comes down on the flight.
    #[test]
    fn a_jump_on_a_flight_between_two_walls_comes_down_on_it() {
        let mut prisms = vec![
            Prism::rect(-5.0, -0.75, 12.0, -0.45, -1.0, 8.0),
            Prism::rect(-5.0, 0.45, 12.0, 0.75, -1.0, 8.0),
        ];
        let tread = |k: u32| (0.205 * k as f32, 0.166 * (k + 1) as f32);
        for k in 0..18 {
            let (x, top) = tread(k);
            prisms.push(stand(Prism::rect(x, -0.45, x + 0.235, 0.45, -1.0, top)));
        }
        let obstacles = Obstacles::from_prisms(&prisms).unwrap();
        let terrain = Terrain::flat(8, 10.0, 0.0).with_obstacles(Arc::new(obstacles));
        for (k, way) in [3, 8, 13]
            .into_iter()
            .flat_map(|k| (0..8).map(move |w| (k, w)))
        {
            let (x, top) = tread(k);
            let (mut server, mut conn) = walker(x + 0.1);
            conn.pos.y = top;
            let (sin, cos) = (way as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
            let dir = Vec3f {
                x: cos,
                y: 0.0,
                z: sin,
            };
            let mut now = Instant::now();
            for n in 0..60 {
                let from = conn.pos;
                (now, _) = walk_for(&mut server, &mut conn, &terrain, dir, 1, n == 0, now);
                assert!(
                    conn.pos.z.abs() <= 0.45 - BODY_RADIUS + 0.01
                        && from.xz_distance_to(conn.pos) <= BODY_RADIUS + 0.01,
                    "off tread {k}, way {way}, tick {n}: {from:?} to {:?}",
                    conn.pos
                );
                if n > 2 && !conn.vertical.airborne {
                    break;
                }
            }
            assert!(
                !conn.vertical.airborne,
                "off tread {k}, way {way}: still up"
            );
        }
    }

    /// The walk soak's finds (2026-12-23): a body in a step's footprint, or
    /// swimming up to a bank, under a slab too low for it to stand up there. It
    /// keeps the floor it is on, and its place in the water.
    #[test]
    fn a_step_up_with_no_room_for_the_head_is_not_taken_on_the_spot_or_out_of_the_water() {
        let low = [
            stand(Prism::rect(-1.0, -1.0, 1.0, 1.0, -1.0, 0.45)),
            stand(Prism::rect(-2.0, -2.0, 2.0, 2.0, 2.2, 2.5)),
        ];
        let terrain = Terrain::flat(8, 10.0, 0.0)
            .with_obstacles(Arc::new(Obstacles::from_prisms(&low).unwrap()));
        let (mut server, mut conn) = walker(0.5);
        walk_for(
            &mut server,
            &mut conn,
            &terrain,
            Vec3f::ZERO,
            5,
            false,
            Instant::now(),
        );
        assert!(conn.pos.x == 0.5 && conn.pos.y == 0.0, "{:?}", conn.pos);
        // In the air there it comes down past the step, and does not hang over it.
        conn.pos.y = 0.1;
        conn.vertical = fall::jump(0.1);
        let now = Instant::now();
        walk_for(
            &mut server,
            &mut conn,
            &terrain,
            Vec3f::ZERO,
            20,
            false,
            now,
        );
        assert!(
            conn.pos.x == 0.5 && conn.pos.y == 0.0 && !conn.vertical.airborne,
            "{:?}",
            conn.pos
        );

        // The lake's west bank under a slab 2 cm over the head of a body afloat:
        // the first ground it would stand on is higher than that.
        let slab = [stand(Prism::rect(-9.0, -5.0, 0.0, 5.0, 9.72, 10.0))];
        let terrain = lake().with_obstacles(Arc::new(Obstacles::from_prisms(&slab).unwrap()));
        let (mut server, mut conn) = body_at(&terrain, 2.0);
        conn.pos.y = 7.7;
        let mut now = Instant::now();
        for _ in 0..120 {
            now = swim(&mut server, &mut conn, &terrain, WEST, 1, now);
            assert!(
                conn.pos.y + BODY_HEIGHT <= 9.72,
                "its head is in the slab: {:?}",
                conn.pos
            );
        }
        assert!(conn.swimming && conn.pos.x < -3.0, "{:?}", conn.pos);

        // Wading off dry ground into a pool that would float it 5 cm up, under a
        // slab 3 cm over its head.
        let pool = water::Water {
            name: "a pool".into(),
            center: [0.0, 0.0],
            level: water::FLOAT_DRAFT + 0.05,
            radius: 5.0,
        };
        let over_its_head = BODY_HEIGHT + 0.03;
        let slab = [stand(Prism::rect(
            -20.0,
            -5.0,
            20.0,
            5.0,
            over_its_head,
            2.5,
        ))];
        let terrain = Terrain::flat(8, 10.0, 0.0)
            .with_waters(Arc::new(water::Waters::new(vec![pool]).unwrap()))
            .with_obstacles(Arc::new(Obstacles::from_prisms(&slab).unwrap()));
        let (mut server, mut conn) = walker(-12.0);
        let mut now = Instant::now();
        for _ in 0..30 {
            (now, _) = walk_for(&mut server, &mut conn, &terrain, EAST, 1, false, now);
            assert!(
                conn.pos.y + BODY_HEIGHT <= over_its_head + 1e-4,
                "its head is in the slab: {:?}",
                conn.pos
            );
        }
        assert!(conn.swimming && conn.pos.y > 0.0, "{:?}", conn.pos);
    }

    /// A swimmer coming up under a pier stops with its head under the planks:
    /// straight up, on its way in under their edge, and pressed against the
    /// lake's east face.
    #[test]
    fn a_swimmer_comes_up_under_a_pier_no_further_than_its_head_has_room() {
        let planks = 9.3;
        let pier = [stand(Prism::rect(1.0, -5.0, 9.0, 5.0, planks, 9.6))];
        let terrain = lake().with_obstacles(Arc::new(Obstacles::from_prisms(&pier).unwrap()));
        let up = |x: f32, y: f32| Vec3f { x, y, z: 0.0 };
        // Under the edge from eight heights, so that one of them comes to it with
        // its head a hand under the planks.
        let edge = (0..8).map(|k| (0.0, 6.65 + 0.01 * k as f32, up(0.7, 0.7)));
        for (x, y, way) in [(3.0, 4.0, up(0.0, 1.0)), (6.0, 4.0, up(0.7, 0.7))]
            .into_iter()
            .chain(edge)
        {
            let (mut server, mut conn) = body_at(&terrain, x);
            conn.pos.y = y;
            let mut now = Instant::now();
            for _ in 0..60 {
                now = swim(&mut server, &mut conn, &terrain, way, 1, now);
                assert!(
                    terrain.obstacles().is_free_at(
                        P2::of(conn.pos),
                        BODY_RADIUS,
                        Span::in_air(conn.pos.y)
                    ),
                    "from ({x}, {y}): its head is in the planks: {:?}",
                    conn.pos
                );
            }
            let head = conn.pos.y + BODY_HEIGHT;
            assert!(head > planks - 0.01, "from ({x}, {y}): {:?}", conn.pos);
        }
    }
}
