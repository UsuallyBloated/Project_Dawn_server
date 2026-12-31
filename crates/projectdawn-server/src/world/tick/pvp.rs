//! The /pvp flag goes off (step 3b): some seconds after its owner asked for it.

use super::*;

/// How long /pvp stays on once it is turned off: long enough for whoever was
/// struck to strike back.
///
/// It went off at once until 2026-12-31. Somebody who turned it on in the tick
/// their blow landed and off in the next could be struck back in one tick in
/// forty, for as long as they liked, and a chat macro would do it.
pub(in crate::world) const PVP_OFF_AFTER: Duration = Duration::from_secs(10);

pub(super) fn turn_pvp_off(world: &mut WorldState, now: Instant) {
    let WorldState {
        server,
        connections,
        ..
    } = world;
    for (cid, conn) in connections.iter_mut() {
        if conn.pvp_off_at.is_none_or(|at| now < at) {
            continue;
        }
        conn.pvp_off_at = None;
        conn.pvp_override_on = false;
        tracing::info!(char_id = conn.char_id, "PvP override went off");
        handlers::send_system_line(&mut *server, *cid, "PvP override: off");
    }
}
