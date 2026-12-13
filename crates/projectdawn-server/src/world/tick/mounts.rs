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
/// fight (a blow dealt or taken, or a hostile spell cast, inside
/// `MOUNT_COMBAT_LOCKOUT`, or a mob that hunts them, `hunted`), falling,
/// swimming, unable to move, or inside the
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
        || recent(conn.last_hostile_cast_at, MOUNT_COMBAT_LOCKOUT)
    {
        Some(IN_COMBAT)
    } else if conn.vertical.airborne {
        Some("You cannot take to the air while falling.")
    } else if conn.swimming {
        Some("You cannot take to the air from the water.")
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

/// Get off: let only near the floor (`MOUNT_LAND_HEIGHT`) and over a landing
/// spot (`movement::landing_spot`: bare, dry ground a foot could reach from
/// the town, with room for a body). The rider is set on the ground there, the
/// last of the way for nothing: no drop a body could steer onto a top.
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
    let Some(spot) = movement::landing_spot(terrain, p.x, p.z) else {
        send_line(server, cid, "You cannot land here.");
        return;
    };
    if conn
        .mount_changed_at
        .is_some_and(|t| now.saturating_duration_since(t) < MOUNT_CHANGE_COOLDOWN)
    {
        send_line(server, cid, "You must wait a moment.");
        return;
    }
    conn.end_flight();
    conn.vertical = fall::Vertical::default();
    conn.pos = spot;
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

/// Step 5m: a rider who no longer holds their mount's item comes down at the
/// last spot they could have been let down on (`Mount::landing`), and pays
/// what a fall from their height over the floor under them costs (nothing
/// over water deep enough to catch a fall). Not a fall from where they are:
/// a falling body steers, and could come down on a perch no foot reaches or
/// on the mountains past the zone's edge (a review finding, 2026-12-12).
/// Then whoever's mount changed since they were last told is told, the rider
/// and the players who can see them.
pub(super) fn fan_out_mounts(world: &mut WorldState, now: Instant, in_world_ids: &[ClientId]) {
    let WorldState {
        server,
        connections,
        aoi,
        terrain,
        ..
    } = world;
    for player_id in in_world_ids {
        let Some(conn) = connections.get_mut(player_id) else {
            continue;
        };
        if let Some(m) = conn.mount() {
            if !conn.inventory.holds(m.item_path) {
                let p = conn.pos;
                let ground = terrain.ground(p.x, p.z);
                let cushioned = terrain
                    .water_level(p.x, p.z)
                    .is_some_and(|level| level - ground >= crate::world::water::CUSHION_DEPTH);
                let drop = p.y - movement::mount_floor(terrain, p.x, p.z, p.y);
                conn.teleport_to(m.landing);
                conn.mount_changed_at = Some(now);
                tracing::info!(
                    char_id = conn.char_id,
                    drop_m = drop,
                    x = m.landing.x,
                    z = m.landing.z,
                    "mount lost in the air"
                );
                handlers::send_teleport(&mut *server, *player_id, m.landing);
                handlers::send_system_line(
                    &mut *server,
                    *player_id,
                    "Your mount is gone, and you fall!",
                );
                movement::land(
                    &mut *server,
                    *player_id,
                    conn,
                    fall::Landing {
                        impact_speed: 0.0,
                        drop: drop.max(0.0),
                        harmless: cushioned,
                    },
                    now,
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
        conn.last_hostile_cast_at = Some(later);
        assert_eq!(
            mount_refusal(&conn, false, later),
            Some(IN_COMBAT),
            "a hostile spell cast counts, on a player struck from range too"
        );
        conn.last_hostile_cast_at = None;
        conn.swimming = true;
        assert!(
            mount_refusal(&conn, false, later).is_some(),
            "no takeoff from the water"
        );
        conn.swimming = false;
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
    use crate::world::obstacles::{BODY_HEIGHT, BODY_RADIUS};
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

    /// Ground rising under a deck is no way into it: a rider skimming the
    /// slope stops where its head would meet the underside, and nothing it
    /// presses lifts it into the solid. (Let into it, the body was thrown out
    /// sideways by the obstacle rule, 2.4 m under the rest of the deck in one
    /// tick; the review's case had it climb up through instead.)
    #[test]
    fn a_rider_never_puts_its_head_into_an_underside() {
        // A 40 m plate of 1 m cells, its ground rising 1 m in 10 along +x
        // from x = 0; a deck from x = 4 to 8, its underside 2.6 m up, its
        // top 3 m.
        let n = 41;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 0..n {
                h[iz * n + ix] = (ix as f32 - 20.0).max(0.0) * 0.1;
            }
        }
        let mut deck = Prism::rect(4.0, -10.0, 8.0, 10.0, 2.6, 3.0);
        deck.flags |= crate::world::obstacles::FLAG_STAND;
        let obstacles = Obstacles::from_prisms(&[deck]).expect("one prism");
        let t = Terrain::from_heights(40, 1.0, [0.0; 3], 0.0, h)
            .expect("a valid ground")
            .with_obstacles(std::sync::Arc::new(obstacles));
        let mut p = V(0.0, 0.0, 0.0);
        // Skimming the slope under the deck, then pressing up.
        for k in 0..400 {
            let dir = if k < 200 {
                V(1.0, 0.0, 0.0)
            } else {
                V(1.0, 1.0, 0.0)
            };
            let next = movement::mount_step(&t, p, dir.clamp_length(1.0), 0.25).0;
            assert!(
                ((next.x - p.x).powi(2) + (next.z - p.z).powi(2)).sqrt() <= 0.25 + 1e-3,
                "thrown from {p:?} to {next:?} (step {k})"
            );
            p = next;
            let over_deck = p.x > 4.0 - BODY_RADIUS && p.x < 8.0 + BODY_RADIUS;
            assert!(
                !over_deck || p.y + BODY_HEIGHT <= 2.6 + 1e-3 || p.y >= 3.0 - 1e-3,
                "head inside the deck at {p:?} (step {k})"
            );
        }
    }

    /// A rider is let down only on bare ground: never on a top (a crag, a
    /// roof) whatever the cell under it, never under one, and never beside a
    /// solid it would stand inside.
    #[test]
    fn a_rider_is_let_down_on_bare_ground_only() {
        let mut crag = Prism::rect(10.0, -2.0, 14.0, 2.0, 0.0, 17.0);
        crag.flags |= crate::world::obstacles::FLAG_STAND;
        // And a bridge's deck, over open ground: no letting down under it
        // either (its top is over the spot).
        let mut bridge = Prism::rect(-20.0, -2.0, -10.0, 2.0, 2.5, 3.0);
        bridge.flags |= crate::world::obstacles::FLAG_STAND;
        let obstacles = Obstacles::from_prisms(&[crag, bridge]).expect("two prisms");
        let t = Terrain::flat(40, 10.0, 0.0).with_obstacles(std::sync::Arc::new(obstacles));
        assert!(
            movement::landing_spot(&t, -15.0, 0.0).is_none(),
            "let down under the bridge"
        );
        let on_top = movement::landing_spot(&t, 12.0, 0.0);
        assert!(on_top.is_none(), "let down on the crag's top: {on_top:?}");
        let (_, over_top) = movement::mount_step(&t, V(12.0, 18.0, 0.0), Vec3f::ZERO, 1.0);
        assert!(over_top.is_none(), "saved on the crag's top: {over_top:?}");
        assert!(
            movement::landing_spot(&t, 10.0 - BODY_RADIUS * 0.5, 0.0).is_none(),
            "let down half inside the crag"
        );
        let beside = movement::landing_spot(&t, 0.0, 0.0).expect("bare ground");
        assert!(beside.y.abs() < 1e-3);
    }

    /// Flown off a plateau's edge (x = 0, the plateau west of it) high over
    /// it, a rider comes down at most a
    /// tick's reach a tick toward its new ceiling, not all at once.
    #[test]
    fn a_rider_off_a_plateau_comes_down_a_reach_a_tick() {
        let n = 41;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 0..20 {
                h[iz * n + ix] = 100.0;
            }
        }
        let t = Terrain::from_heights(40, 10.0, [0.0; 3], 0.0, h).expect("a valid ground");
        let mut p = V(-20.0, 100.0 + MOUNT_MAX_HEIGHT, 0.0);
        for _ in 0..200 {
            let next = movement::mount_step(&t, p, V(1.0, 0.0, 0.0), 1.0).0;
            assert!(
                next.y >= p.y - 1.0 - 1e-3,
                "dropped {} m in a tick",
                p.y - next.y
            );
            p = next;
        }
        assert!(p.x > 50.0, "never flew off the edge: {p:?}");
        let floor = movement::mount_floor(&t, p.x, p.z, p.y);
        assert!(
            p.y <= floor + MOUNT_MAX_HEIGHT + 1e-3,
            "never came down: {p:?}"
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
        // The rider's pet is on the ground, and fair game; the rider's own
        // pet fights nobody's.
        assert!(crate::world::combat::can_attack_pet_of(&b, &a));
        assert!(!crate::world::combat::can_attack_pet_of(&a, &b));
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
