//! Player flight (the client repo's docs/design/player_flight.md): getting on
//! and off a flying mount (step 4hh-mount, after the consumables, where a
//! mount item's use is queued), and telling the rider and the players who can
//! see them what they ride (step 5m, after the pose relay).
//!
//! A rider flies by the movement step's `mount_step`. Getting on is refused in
//! a fight, while falling, rooted, stunned or mezzed, or right after the last
//! change; getting off is let only near the ground over ground a foot could
//! reach from the town. A rider who no longer holds the mount's item (sold,
//! traded, dropped or banked in the air) has nothing under them, and falls.

use super::*;
use crate::world::connection::{Flight, Mount};
use crate::world::{fall, MOUNT_CHANGE_COOLDOWN, MOUNT_COMBAT_LOCKOUT, MOUNT_LAND_HEIGHT};

/// The refusal for getting on in a fight.
pub(crate) const IN_COMBAT: &str = "You cannot take to the air in the middle of a fight.";

pub(super) fn apply_mounts(
    world: &mut WorldState,
    q: &mut Intents,
    now: Instant,
    in_world_recipients_now: &[ClientId],
) {
    if q.mount_requests.is_empty() {
        return;
    }
    let WorldState {
        server,
        connections,
        enemies,
        terrain,
        ..
    } = world;
    let mut takeoffs = Vec::new();
    for request in std::mem::take(&mut q.mount_requests) {
        match request {
            MountRequest::Use { cid, item } => {
                let Some(conn) = connections.get_mut(&cid) else {
                    continue;
                };
                match conn.mount() {
                    // Used again in the air: get off.
                    Some(m) if m.item_path == item.path => {
                        dismount(&mut *server, cid, conn, terrain, now)
                    }
                    Some(_) => send_line(&mut *server, cid, "You are already riding."),
                    None if conn.is_flying() => {
                        send_line(&mut *server, cid, "You are already flying.")
                    }
                    None => {
                        let hunted = enemies.values().any(|e| {
                            e.is_alive()
                                && e.owner.is_none()
                                && (e.target == Some(cid as EntityId)
                                    || e.threat.contains_key(&(cid as EntityId)))
                        });
                        if let Some(why) = mount_refusal(conn, hunted, now) {
                            send_line(&mut *server, cid, why);
                            continue;
                        }
                        if !terrain.flight_map().landable(conn.pos.x, conn.pos.z) {
                            send_line(&mut *server, cid, "There is no room to take off here.");
                            continue;
                        }
                        climb_on(&mut *server, cid, conn, terrain, item, now);
                        takeoffs.push(cid);
                    }
                }
            }
            MountRequest::Dismount { cid } => {
                if let Some(conn) = connections.get_mut(&cid) {
                    if conn.mount().is_some() {
                        dismount(&mut *server, cid, conn, terrain, now);
                    } else {
                        send_line(&mut *server, cid, "You are not riding anything.");
                    }
                }
            }
        }
    }
    if !takeoffs.is_empty() {
        spawning::settle_takeoffs(
            &mut *server,
            &mut *connections,
            &mut *enemies,
            in_world_recipients_now,
            takeoffs,
        );
    }
}

/// Why this player may not get on a mount now, if they may not: dead, in a
/// fight (a blow dealt or taken inside `MOUNT_COMBAT_LOCKOUT`, or a mob that
/// hunts them, `hunted`), falling, unable to move, or inside the
/// `MOUNT_CHANGE_COOLDOWN` of their last getting on or off.
pub(crate) fn mount_refusal(
    conn: &PerConnection,
    hunted: bool,
    now: Instant,
) -> Option<&'static str> {
    let recent = |t: Option<Instant>, window: std::time::Duration| {
        t.is_some_and(|t| now.saturating_duration_since(t) < window)
    };
    if conn.hp <= 0.0 || conn.death_processed {
        Some("You cannot do that while dead.")
    } else if hunted
        || recent(conn.last_damaged_at, MOUNT_COMBAT_LOCKOUT)
        || recent(conn.last_attack_at, MOUNT_COMBAT_LOCKOUT)
    {
        Some(IN_COMBAT)
    } else if conn.vertical.airborne {
        Some("You cannot take to the air while falling.")
    } else if buffs::is_rooted(&conn.active_buffs)
        || buffs::is_stunned(&conn.active_buffs)
        || buffs::is_mezzed(&conn.active_buffs)
    {
        Some("You cannot move.")
    } else if recent(conn.mount_changed_at, MOUNT_CHANGE_COOLDOWN) {
        Some("You must wait a moment.")
    } else {
        None
    }
}

/// Get on: the rider flies from where they stand, at the mount's speed, and
/// is saved here until they fly over landable ground somewhere else.
fn climb_on(
    server: &mut RenetServer,
    cid: ClientId,
    conn: &mut PerConnection,
    terrain: &crate::world::terrain::Terrain,
    item: &'static crate::world::items::Item,
    now: Instant,
) {
    conn.vertical = fall::Vertical::default();
    conn.is_sitting = false;
    conn.flight = Some(Flight {
        speed: item.flight_speed,
        ground_y: terrain.ground(conn.pos.x, conn.pos.z),
        mount: Some(Mount {
            kind: item.mount_kind.as_str(),
            item_path: item.path.as_str(),
            landing: conn.pos,
        }),
    });
    conn.last_attacked_enemy = None;
    conn.last_attacked_at = None;
    conn.mount_changed_at = Some(now);
    tracing::info!(
        char_id = conn.char_id,
        mount = %item.mount_kind,
        x = conn.pos.x,
        y = conn.pos.y,
        z = conn.pos.z,
        "mount on"
    );
    send_line(
        server,
        cid,
        &format!(
            "You climb onto your {}. Fly low and use it again (or /dismount) to land.",
            item.name
        ),
    );
}

/// Get off: let only near the floor (`MOUNT_LAND_HEIGHT`) and over ground a
/// foot could reach from the town. The rider drops the last of the way for
/// nothing, as a GM's `/fly off` does.
fn dismount(
    server: &mut RenetServer,
    cid: ClientId,
    conn: &mut PerConnection,
    terrain: &crate::world::terrain::Terrain,
    now: Instant,
) {
    let p = conn.pos;
    let floor = movement::mount_floor(terrain, p.x, p.z, p.y);
    if p.y - floor > MOUNT_LAND_HEIGHT {
        send_line(server, cid, "You are too high to get off. Fly lower first.");
        return;
    }
    if !terrain.flight_map().landable(p.x, p.z) {
        send_line(server, cid, "You cannot land here.");
        return;
    }
    if conn
        .mount_changed_at
        .is_some_and(|t| now.saturating_duration_since(t) < MOUNT_CHANGE_COOLDOWN)
    {
        send_line(server, cid, "You must wait a moment.");
        return;
    }
    conn.end_flight();
    conn.vertical = fall::harmless_drop(p.y);
    conn.mount_changed_at = Some(now);
    tracing::info!(
        char_id = conn.char_id,
        x = p.x,
        y = p.y,
        z = p.z,
        "mount off"
    );
    send_line(server, cid, "You land.");
}

fn send_line(server: &mut RenetServer, cid: ClientId, line: &str) {
    handlers::send_system_line(server, cid, line);
}

/// Step 5m: a rider who no longer holds their mount's item falls from where
/// they are (a real fall: it costs what the height costs); then whoever's
/// mount changed since they were last told is told, the rider and the
/// players who can see them.
pub(super) fn fan_out_mounts(world: &mut WorldState, now: Instant, in_world_ids: &[ClientId]) {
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
        if let Some(m) = conn.mount() {
            if !conn.inventory.holds(m.item_path) {
                conn.end_flight();
                conn.vertical = fall::Vertical {
                    airborne: true,
                    vy: 0.0,
                    from_y: conn.pos.y,
                    harmless: false,
                };
                conn.mount_changed_at = Some(now);
                tracing::info!(char_id = conn.char_id, "mount lost in the air");
                handlers::send_system_line(
                    &mut *server,
                    *player_id,
                    "Your mount is gone, and you fall!",
                );
            }
        }
        let riding = conn.flight.and_then(|f| f.mount.map(|m| (m.kind, f.speed)));
        if riding == conn.mount_told {
            continue;
        }
        conn.mount_told = riding;
        let (kind, speed) = riding.unwrap_or(("", 0.0));
        let visible = aoi.entities_visible_from(conn.aoi_cell);
        let recipients: Vec<ClientId> = in_world_ids
            .iter()
            .filter(|cid| **cid == *player_id || visible.contains(*cid))
            .copied()
            .collect();
        handlers::send_player_mount(&mut *server, &recipients, conn.char_id as u64, kind, speed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The getting-on rule, in order: dead, a fight, falling, held, too soon.
    #[test]
    fn a_mount_is_refused_in_a_fight_and_taken_after_it() {
        let now = Instant::now();
        let mut conn =
            PerConnection::from_spawn(crate::world::connection::tests::test_spawn(), now);
        assert_eq!(mount_refusal(&conn, false, now), None);
        assert_eq!(
            mount_refusal(&conn, true, now),
            Some(IN_COMBAT),
            "a mob hunts them"
        );
        conn.last_damaged_at = Some(now);
        assert_eq!(mount_refusal(&conn, false, now), Some(IN_COMBAT));
        let later = now + MOUNT_COMBAT_LOCKOUT;
        assert_eq!(
            mount_refusal(&conn, false, later),
            None,
            "the fight is over"
        );
        conn.last_attack_at = Some(later);
        assert_eq!(
            mount_refusal(&conn, false, later),
            Some(IN_COMBAT),
            "a swing dealt counts"
        );
        conn.last_attack_at = None;
        conn.vertical = fall::harmless_drop(10.0);
        assert!(
            mount_refusal(&conn, false, later).is_some(),
            "no mount mid-fall"
        );
        conn.vertical = fall::Vertical::default();
        conn.mount_changed_at = Some(later);
        assert_eq!(
            mount_refusal(&conn, false, later),
            Some("You must wait a moment.")
        );
        conn.hp = 0.0;
        assert_eq!(
            mount_refusal(&conn, false, later),
            Some("You cannot do that while dead.")
        );
    }

    use crate::world::connection::Vec3f;
    use crate::world::obstacles::{Obstacles, Prism};
    use crate::world::terrain::Terrain;
    use crate::world::MOUNT_MAX_HEIGHT;

    const V: fn(f32, f32, f32) -> Vec3f = |x, y, z| Vec3f { x, y, z };

    /// A 20 x 20 grid of 10 m cells (-100 to 100) with mountains `wall` high
    /// round the outer three rings of cells, a floor at 0 inside.
    fn basin(wall: f32) -> Terrain {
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

    /// Flown hard at the mountains, a rider ends where the flight map holds
    /// it and never over the plate's rim, however long it presses; climbing,
    /// it stops `MOUNT_MAX_HEIGHT` over its floor.
    #[test]
    fn a_rider_is_held_inside_the_zone_and_under_its_ceiling() {
        let t = basin(400.0);
        let map = t.flight_map();
        let mut p = V(0.0, 1.0, 0.0);
        for _ in 0..2000 {
            p = movement::mount_step(&t, p, V(-1.0, 1.0, -1.0).clamp_length(1.0), 2.0).0;
            assert!(map.flyable(p.x, p.z), "left the flyable cells at {p:?}");
            let floor = movement::mount_floor(&t, p.x, p.z, p.y);
            assert!(
                p.y <= floor + MOUNT_MAX_HEIGHT + 1e-3,
                "above the ceiling at {p:?}"
            );
            assert!(p.y >= floor - 1e-3, "under the floor at {p:?}");
        }
        assert!(p.x > -100.0 && p.z > -100.0);
    }

    /// Ground rising faster than the rider can climb in a tick is a wall: flown
    /// straight at a cliff it stops; climbing, it goes up and over.
    #[test]
    fn a_cliff_is_climbed_not_flown_into() {
        // A 30 m step at x = 0 across the whole basin floor.
        let n = 21;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 10..n {
                h[iz * n + ix] = 30.0;
            }
        }
        let t = Terrain::from_heights(20, 10.0, [0.0; 3], 0.0, h).expect("a valid ground");
        let mut p = V(-20.0, 0.0, 0.0);
        for _ in 0..100 {
            p = movement::mount_step(&t, p, V(1.0, 0.0, 0.0), 1.0).0;
        }
        assert!(p.x < 0.0 && p.y < 1.0, "flew into the cliff: {p:?}");
        for _ in 0..200 {
            p = movement::mount_step(&t, p, V(1.0, 1.0, 0.0).clamp_length(1.0), 1.0).0;
        }
        assert!(p.x > 10.0 && p.y >= 30.0, "never got over the top: {p:?}");
    }

    /// A house stops a rider flying at it low, and is flown over high; a rider
    /// coming down onto its roof lands on the roof, never inside it.
    #[test]
    fn a_rider_flies_over_a_house_and_never_through_it() {
        // A floor, as every solid in the zone is since 2026-12-11 (a solid
        // that is no floor is a column of any height to every body).
        let mut house = Prism::rect(10.0, -10.0, 20.0, 10.0, 0.0, 6.0);
        house.flags |= crate::world::obstacles::FLAG_STAND;
        let obstacles = Obstacles::from_prisms(&[house]).expect("one prism");
        let t = Terrain::flat(40, 10.0, 0.0).with_obstacles(std::sync::Arc::new(obstacles));
        let mut low = V(0.0, 1.0, 0.0);
        for _ in 0..100 {
            low = movement::mount_step(&t, low, V(1.0, 0.0, 0.0), 0.5).0;
        }
        assert!(low.x < 10.0, "flew through the wall: {low:?}");
        let mut high = V(0.0, 8.0, 0.0);
        for _ in 0..60 {
            high = movement::mount_step(&t, high, V(1.0, 0.0, 0.0), 0.5).0;
        }
        assert!(high.x > 20.0, "did not clear the roof: {high:?}");
        let mut down = V(15.0, 12.0, 0.0);
        for _ in 0..100 {
            down = movement::mount_step(&t, down, V(0.0, -1.0, 0.0), 0.5).0;
        }
        assert!(
            (down.y - 6.0).abs() < 1e-3,
            "came down through the roof: {down:?}"
        );
    }

    /// Nobody fights a rider, and a rider fights nobody, whatever their PvP flags.
    #[test]
    fn nobody_fights_to_or_from_the_air() {
        let now = Instant::now();
        let mut a = PerConnection::from_spawn(crate::world::connection::tests::test_spawn(), now);
        let mut b = PerConnection::from_spawn(crate::world::connection::tests::test_spawn(), now);
        a.pvp_override_on = true;
        b.pvp_override_on = true;
        assert!(crate::world::combat::can_attack(&a, &b, None, None));
        a.flight = Some(Flight {
            speed: 16.0,
            ground_y: 0.0,
            mount: Some(Mount {
                kind: "griffon",
                item_path: "x",
                landing: a.pos,
            }),
        });
        assert!(!crate::world::combat::can_attack(&a, &b, None, None));
        assert!(!crate::world::combat::can_attack(&b, &a, None, None));
    }

    /// Where a rider may be let down is ground a foot reaches; the spot a save
    /// writes follows the rider over it and stays put over a lake.
    #[test]
    fn the_landing_spot_is_dry_ground_a_foot_reaches() {
        let t = basin(400.0);
        let (_, at_town) = movement::mount_step(&t, V(0.0, 20.0, 0.0), Vec3f::ZERO, 1.0);
        let spot = at_town.expect("the town is landable");
        assert!(
            spot.y.abs() < 1e-3,
            "saved on the ground, not in the air: {spot:?}"
        );
        let (_, over_wall) = movement::mount_step(&t, V(-90.0, 450.0, -90.0), Vec3f::ZERO, 1.0);
        assert!(over_wall.is_none(), "the mountains are no landing");
    }
}
