//! The pose relay (step 5p, after movement, the breath, the death sweep and
//! regen, before the position fan): each player's pose, worked out from the
//! server's own state (`PerConnection::pose`), told to the players who can
//! see them when it changes. The client repo's docs/design/pose_relay.md.
//!
//! Cosmetic: nothing reads a pose back. The audience is exactly the players
//! who receive the player's `Position` (the AOI view), never the player. A
//! newcomer is given the pose with the spawn (`handlers::send_entity_spawn`).

use super::*;

pub(super) fn fan_out_poses(world: &mut WorldState, now: Instant, in_world_ids: &[ClientId]) {
    let WorldState {
        server,
        connections,
        aoi,
        ..
    } = world;
    for player_id in in_world_ids {
        let Some(conn) = connections.get_mut(player_id) else {
            continue;
        };
        // Recorded as told whether or not anyone is watching: what is told
        // is what every viewer holds, and a later newcomer is given it.
        let Some(pose) = conn.pose_due(now) else {
            continue;
        };
        let id = conn.char_id as u64;
        let visible = aoi.entities_visible_from(conn.aoi_cell);
        let recipients: Vec<ClientId> = in_world_ids
            .iter()
            .filter(|cid| **cid != *player_id && visible.contains(*cid))
            .copied()
            .collect();
        handlers::send_player_pose(&mut *server, &recipients, id, pose);
    }
}
