//! The doors' step: what players and creatures asked of the doors this tick, and the
//! open ones that shut by themselves. Runs before the movement step, so a door opened
//! now is walked through now. The rules are world/doors.rs.

use super::*;
use crate::world::doors::{
    can_touch, doorway_held, within_reach, Passer, DOORWAY_LEAD_SECS, DOOR_CLOSE_SECS,
};
use crate::world::obstacles::P2;

pub(super) fn run_doors(
    world: &mut WorldState,
    q: &mut Intents,
    now: Instant,
    in_world_recipients_now: &[ClientId],
) {
    let WorldState {
        server,
        connections,
        enemies,
        terrain,
        open_since,
        ..
    } = world;
    let obstacles = terrain.obstacles();
    if obstacles.door_count() == 0 {
        return;
    }
    let mut changed: Vec<(u16, bool)> = Vec::new();

    // A creature opens the door it is held at, and is never refused: it is
    // standing against it.
    for door in q.mob_door_intents.drain(..) {
        if obstacles.set_open(door, true) {
            open_since.insert(door, now);
            changed.push((door, true));
        }
    }

    // Everyone a closing door could close on: the living in the world, a body
    // whose player dropped included, and every living creature. A GM in flight
    // passes through walls, and the dead are in nobody's way. Listed only when
    // a door is to shut.
    let mut bodies: Option<Vec<Passer>> = None;
    let mut held = |door: u16| {
        let bodies = bodies.get_or_insert_with(|| {
            let mut out: Vec<Passer> = connections
                .values()
                .filter(|c| c.in_world && c.hp > 0.0 && !c.death_processed && !c.is_flying())
                .map(|c| {
                    let moving = c.linkdead_since.is_none()
                        && c.last_move_received
                            .is_some_and(|t| now.duration_since(t) < STALE_MOVE_THRESHOLD);
                    let reach = if moving {
                        RUN_SPEED * DOORWAY_LEAD_SECS
                    } else {
                        0.0
                    };
                    Passer {
                        at: c.pos,
                        lead: P2::new(c.latest_direction.x * reach, c.latest_direction.z * reach),
                    }
                })
                .collect();
            out.extend(
                enemies
                    .values()
                    .filter(|e| e.is_alive())
                    .map(|e| Passer::standing(e.pos)),
            );
            out
        });
        doorway_held(obstacles, door, bodies)
    };

    for (client_id, id, open) in q.use_door_intents.drain(..) {
        let Some(conn) = connections.get(&client_id).filter(|c| c.in_world) else {
            continue;
        };
        let Some(door) = obstacles.door(id) else {
            // No honest client names a door that is not there.
            tracing::info!(char_id = conn.char_id, door = id, "UseDoor names no door");
            continue;
        };
        // An honest client asks only from within reach, so either refusal here
        // is a body that moved since, or a modified client.
        if !within_reach(conn.pos, &door) {
            tracing::info!(char_id = conn.char_id, door = id, pos = ?conn.pos, "UseDoor rejected — out of reach");
            handlers::send_refusal(&mut *server, client_id, "That door is too far away.");
            continue;
        }
        if !can_touch(terrain, conn.pos, &door) {
            tracing::info!(char_id = conn.char_id, door = id, pos = ?conn.pos, "UseDoor rejected — a wall between");
            handlers::send_refusal(
                &mut *server,
                client_id,
                "You cannot reach that door from here.",
            );
            continue;
        }
        if obstacles.is_open(id) == open {
            // Someone else got to it first, or it shut by itself meanwhile.
            continue;
        }
        if !open && held(id) {
            handlers::send_refusal(&mut *server, client_id, "Someone is in the doorway.");
            continue;
        }
        if obstacles.set_open(id, open) {
            if open {
                open_since.insert(id, now);
            } else {
                open_since.remove(&id);
            }
            changed.push((id, open));
            tracing::debug!(char_id = conn.char_id, door = id, open, "door worked");
        }
    }

    // Open long enough: it shuts, or waits for whoever is in the doorway and
    // tries again next tick.
    open_since.retain(|&id, since| {
        if now.duration_since(*since).as_secs_f32() < DOOR_CLOSE_SECS || held(id) {
            return true;
        }
        if obstacles.set_open(id, false) {
            changed.push((id, false));
        }
        false
    });

    for (id, open) in changed {
        handlers::fan_out_door_state(&mut *server, in_world_recipients_now, id, open);
    }
}
