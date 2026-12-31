//! Vehicles (the client repo's docs/design/vehicles.md, slice 1a: seats only). A plain
//! account uses a deed and the server puts its vehicle under them and flies it; everyone
//! in view is told the vehicle and who sits where; anyone in reach may take a free seat
//! and rides with no control of it; nobody leaves a vehicle except low over ground a body
//! may stand on, and whoever is aboard when it ends is set down on such ground; a seat
//! is no place to fight, cast, drop or earn from. Every test here fails on the server
//! before vehicles, which knew neither `Board` nor a vehicle.
//!
//! Slice 1b (boats): a rowboat is launched on the water beside its owner and nowhere
//! else, a swimmer climbs in, it is rowed across the lake at the height of the water,
//! and whoever leaves it (by the word, when it is put away, by quitting) is in the
//! water where it lay. It fails on the server before boats, which knew no vehicle that
//! floats and refused every seat to a swimmer.

use crate::common::*;
use projectdawn_server::world::terrain::Terrain;
use projectdawn_server::world::water::{Water, Waters, FLOAT_DRAFT};
use protocol::world::{ANY_SEAT, VEHICLE_ID_BASE};
use std::sync::Arc;

pub(crate) const ZERO: Vec3 = Vec3 {
    x: 0.0,
    y: 0.0,
    z: 0.0,
};
pub(crate) const UP: Vec3 = Vec3 {
    x: 0.0,
    y: 1.0,
    z: 0.0,
};
pub(crate) const DOWN: Vec3 = Vec3 {
    x: 0.0,
    y: -1.0,
    z: 0.0,
};
const EAST: Vec3 = Vec3 {
    x: 1.0,
    y: 0.0,
    z: 0.0,
};
/// The height of the ground these tests stand on: the harness's plate.
pub(crate) const GROUND: f32 = PLATE_LEVEL;
const FEATHER: &str = "res://data/loot/items/griffon_feather.tres";
const GYRO_KEY: &str = "res://data/loot/items/gyrocopter_key.tres";
const OAR: &str = "res://data/loot/items/rowboat_oar.tres";
const ABOARD: &str = "You cannot do that while aboard.";
/// The one answer to a `Board` for a vehicle that is not there and for one out of reach.
const NOTHING: &str = "There is nothing in reach to board.";
const IN_A_FIGHT: &str = "You cannot board in the middle of a fight.";
pub(crate) const TOO_HIGH: &str = "You are too high to get off. Fly lower first.";

/// The seat changes told about `who`, in order: (vehicle, seat).
pub(crate) fn aboard_of(msgs: &[ServerWorldMsg], who: i64) -> Vec<(Option<u64>, u8)> {
    msgs.iter()
        .filter_map(|m| match m {
            ServerWorldMsg::PlayerAboard {
                id, vehicle, seat, ..
            } if *id == who as u64 => Some((*vehicle, *seat)),
            _ => None,
        })
        .collect()
}

/// The vehicles shown, in order: (id, kind, owner).
pub(crate) fn vehicle_spawns(msgs: &[ServerWorldMsg]) -> Vec<(u64, String, u64)> {
    msgs.iter()
        .filter_map(|m| match m {
            ServerWorldMsg::VehicleSpawn {
                id, kind, owner, ..
            } => Some((*id, kind.clone(), *owner)),
            _ => None,
        })
        .collect()
}

pub(crate) fn despawned(msgs: &[ServerWorldMsg], what: u64) -> bool {
    msgs.iter()
        .any(|m| matches!(m, ServerWorldMsg::EntityDespawn { id } if *id == what))
}

pub(crate) fn teleports(msgs: &[ServerWorldMsg]) -> Vec<Vec3> {
    msgs.iter()
        .filter_map(|m| match m {
            ServerWorldMsg::Teleport { pos } => Some(*pos),
            _ => None,
        })
        .collect()
}

pub(crate) fn says(msgs: &[ServerWorldMsg], prefix: &str) -> bool {
    system_lines(msgs).iter().any(|l| l.starts_with(prefix))
}

/// Keep the links of clients that have nothing to say up through a stretch where
/// another acts: the server drops a client it has not heard from in ten seconds.
pub(crate) fn beat(clients: &mut [&mut WorldClient]) {
    for c in clients.iter_mut() {
        c.send_heartbeat();
        tick_one(&mut c.client, &mut c.transport);
    }
}

/// Do `work` with every one of `clients` kept up meanwhile: making an account hashes a
/// password, which on a loaded machine can outlast those ten seconds.
pub(crate) async fn kept_up<T>(
    clients: &mut [&mut WorldClient],
    work: impl std::future::Future<Output = T>,
) -> T {
    tokio::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return done,
            () = tokio::time::sleep(Duration::from_millis(250)) => beat(clients),
        }
    }
}

/// Steer along `dir` for `ticks` Moves, then a zero Move.
pub(crate) async fn steer(c: &mut WorldClient, seq: &mut u32, dir: Vec3, ticks: u32) {
    for _ in 0..ticks {
        c.send_move(*seq, dir);
        *seq += 1;
        tick_one(&mut c.client, &mut c.transport);
        c.drain_positions();
        next_tick().await;
    }
    c.send_move(*seq, ZERO);
    *seq += 1;
    c.pump_for(Duration::from_millis(150)).await;
}

/// Wait up to 3 s for a system line beginning `prefix`, keeping everything seen.
pub(crate) async fn until_says(c: &mut WorldClient, prefix: &str) -> Vec<ServerWorldMsg> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut out = Vec::new();
    while Instant::now() < deadline {
        out.extend(c.collect_for(Duration::from_millis(100)).await);
        if says(&out, prefix) {
            break;
        }
    }
    out.extend(c.collect_for(Duration::from_millis(300)).await);
    out
}

/// An owner and a watcher beside them: the feather puts a griffon under the owner and
/// both are told the vehicle and the seat; the server flies it; getting off high is
/// refused, low is let, and the griffon goes when its rider is off; a second one
/// straight after waits; the feather destroyed in the air ends the griffon, and its
/// owner is set down under it and pays for the height.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_flies_their_griffon_and_gets_off_near_the_ground() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "vehowna", "Riddo", "Human", "Warrior").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "vehownw", "Watto", "Human", "Warrior").await;
    // Row z = 80 is clear of every camp.
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    set_char_pos(&h.db_url, w_char_id, 4.0, 80.0).await;
    give_char_item(&h.db_url, a_char_id, "base", 0, FEATHER, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let w_token = request_world_token(&h.auth_url, &w_session, w_char_id).await;
    let mut w = WorldClient::start(w_token, &w_session, w_char_id).await;
    pump_all_for(&mut [&mut a, &mut w], Duration::from_millis(400)).await;
    let _ = tokio::join!(
        collect_system(&mut a, Duration::from_millis(200)),
        collect_system(&mut w, Duration::from_millis(200)),
    );
    let mut seq: u32 = 1;

    // On foot, an up Move lifts nobody.
    steer(&mut a, &mut seq, UP, 10).await;
    assert!((own_position_now(&mut a, a_char_id).await.y - GROUND).abs() < 0.05);

    // The feather: a griffon, told to both, its owner at the helm, the feather still
    // in the bag.
    a.send_use_consumable_base(0);
    let (a_msgs, w_msgs) = tokio::join!(
        until_says(&mut a, "You take the helm of your Griffon"),
        collect_system(&mut w, Duration::from_millis(1_000)),
    );
    let shown = vehicle_spawns(&a_msgs);
    assert_eq!(shown.len(), 1, "one vehicle shown to its owner: {a_msgs:?}");
    let (vid, kind, owner) = shown[0].clone();
    assert!(vid >= VEHICLE_ID_BASE, "a vehicle's id is in its own range");
    assert_eq!((kind.as_str(), owner), ("griffon", a_char_id as u64));
    assert_eq!(vehicle_spawns(&w_msgs), shown, "and to the watcher");
    assert_eq!(aboard_of(&a_msgs, a_char_id), vec![(Some(vid), 0)]);
    assert_eq!(aboard_of(&w_msgs, a_char_id), vec![(Some(vid), 0)]);
    let spawn_at = w_msgs
        .iter()
        .position(|m| matches!(m, ServerWorldMsg::VehicleSpawn { .. }));
    let aboard_at = w_msgs
        .iter()
        .position(|m| matches!(m, ServerWorldMsg::PlayerAboard { .. }));
    assert!(
        spawn_at < aboard_at,
        "the vehicle is shown before anyone is seated on it: {w_msgs:?}"
    );
    assert!(
        !a_msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::InventoryDelta { .. })),
        "the feather is not used up: {a_msgs:?}"
    );

    // Up at the griffon's speed: 16 m/s for ten ticks is 8 m. Both are sent where the
    // vehicle is; its rider has no Position of their own.
    steer(&mut a, &mut seq, UP, 10).await;
    let (high, _) = vehicle_position_now(&mut a, vid).await;
    assert!((high.y - GROUND - 8.0).abs() < 1.0, "flew up 8 m: {high:?}");
    let (seen, _) = vehicle_position_now(&mut w, vid).await;
    assert!((seen.y - high.y).abs() < 0.05, "the watcher sees it there");
    assert!(
        own_position(&mut a, a_char_id).await.is_none(),
        "someone aboard is where their seat is: no Position of their own"
    );

    // Too high to get off.
    a.send_disembark();
    let msgs = until_says(&mut a, "You are too high").await;
    assert!(
        aboard_of(&msgs, a_char_id).is_empty() && teleports(&msgs).is_empty(),
        "still aboard: {msgs:?}"
    );
    beat(&mut [&mut w]);

    // Down to the ground and off: both told, the body put on the ground, and the
    // griffon gone with nobody on it.
    steer(&mut a, &mut seq, DOWN, 20).await;
    a.send_disembark();
    let (a_msgs, w_msgs) = tokio::join!(
        until_says(&mut a, "You step down."),
        collect_system(&mut w, Duration::from_millis(1_000)),
    );
    assert_eq!(aboard_of(&a_msgs, a_char_id), vec![(None, 0)]);
    assert_eq!(aboard_of(&w_msgs, a_char_id), vec![(None, 0)]);
    assert!(
        despawned(&a_msgs, vid) && despawned(&w_msgs, vid),
        "a griffon does not wait about empty: {a_msgs:?} {w_msgs:?}"
    );
    let put = teleports(&a_msgs);
    assert!(
        put.len() == 1 && (put[0].y - GROUND).abs() < 0.05,
        "put on the ground: {put:?}"
    );

    // Straight back on: wait a moment.
    beat(&mut [&mut w]);
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You must wait a moment.").await;
    assert!(vehicle_spawns(&msgs).is_empty(), "{msgs:?}");
    steer(&mut a, &mut seq, UP, 10).await;
    assert!(
        (own_position_now(&mut a, a_char_id).await.y - GROUND).abs() < 0.05,
        "on foot again"
    );

    // On again; up some 6.5 m; the feather destroyed in the air: the griffon is gone,
    // its owner is set down on the last spot the vehicle could have let them off over
    // (here, the ground under it) and is charged the fall from its height (a few
    // points). Never a fall from where the seat was, which a body could steer onto a
    // perch.
    pump_all_for(&mut [&mut a, &mut w], Duration::from_millis(2_100)).await;
    beat(&mut [&mut w]);
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You take the helm").await;
    let again = vehicle_spawns(&msgs);
    assert_eq!(again.len(), 1, "{msgs:?}");
    let vid2 = again[0].0;
    assert_ne!(vid2, vid, "a new vehicle, a new id");
    steer(&mut a, &mut seq, UP, 8).await;
    a.send_destroy_item("base", 0, 1);
    let (msgs, w_msgs) = tokio::join!(
        until_says(&mut a, "You hit the ground hard"),
        collect_system(&mut w, Duration::from_millis(1_500)),
    );
    assert!(
        says(&msgs, "Your Griffon is gone, and you fall!"),
        "{msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| matches!(
            m,
            ServerWorldMsg::HealthUpdate { id, hp, max_hp } if *id == a_char_id as u64 && *hp < *max_hp
        )),
        "the height cost hit points: {msgs:?}"
    );
    assert_eq!(aboard_of(&msgs, a_char_id), vec![(None, 0)]);
    assert!(
        despawned(&w_msgs, vid2),
        "the watcher sees it go: {w_msgs:?}"
    );
    let put = teleports(&msgs);
    assert!(
        put.len() == 1
            && (put[0].y - GROUND).abs() < 0.05
            && put[0].x.abs() < 0.5
            && (put[0].z - 80.0).abs() < 0.5,
        "set down on the ground under the vehicle: {put:?}"
    );
    a.pump_for(Duration::from_millis(500)).await;
    let landed = own_position_now(&mut a, a_char_id).await;
    assert!(
        (landed.y - GROUND).abs() < 0.05,
        "on the ground: {landed:?}"
    );

    // Hurt by the fall a moment ago, the owner is in no fight (the ground struck no
    // blow): a Board is answered about the vehicle it names.
    a.send_board(VEHICLE_ID_BASE + 987_654, ANY_SEAT);
    let msgs = until_says(&mut a, NOTHING).await;
    assert!(
        says(&msgs, NOTHING) && !says(&msgs, IN_A_FIGHT),
        "a fall is no fight: {msgs:?}"
    );
}

/// Struck a moment ago, a player is in a fight for ten seconds, and a Board says so
/// whatever id it names: what a body's own state refuses is said before anything about
/// the vehicle, so no answer tells which vehicle ids are out in the zone. The blow counts
/// after the mob that dealt it is gone. What the world does to a body is no fight: a
/// fall's hurt (and a drowning's) refused a seat for ten seconds, so a swimmer out of
/// air could not climb into the boat beside them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_board_in_a_fight_says_so_whatever_it_names_and_a_fall_is_no_fight() {
    let h = start_both().await;
    let (a_session, a_char_id, _stale) =
        provision_client(&h.auth_url, "vehfight", "Brawla", "Human", "Warrior").await;
    let pool = projectdawn_server::db::open(&h.db_url)
        .await
        .expect("open pool");
    projectdawn_server::db::set_account_gm(&pool, "vehfight", true)
        .await
        .expect("set is_gm");
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    a.pump_for(Duration::from_millis(400)).await;
    let _ = collect_system(&mut a, Duration::from_millis(200)).await;
    let made_up = VEHICLE_ID_BASE + 987_654;

    // A fall first: flung five metres, the landing hurts, and it is no fight.
    a.send_dev_fling(5.0);
    let msgs = until_says(&mut a, "You hit the ground hard").await;
    assert!(says(&msgs, "You hit the ground hard"), "{msgs:?}");
    a.send_board(made_up, ANY_SEAT);
    let msgs = until_says(&mut a, NOTHING).await;
    assert!(
        says(&msgs, NOTHING) && !says(&msgs, IN_A_FIGHT),
        "a fall is no fight: {msgs:?}"
    );

    // A mob that notices from 30 m and hits for 1 lands a blow.
    a.send_dev_spawn("Seat Poker", 1, 400.0, 1, 4.0, 30.0);
    let struck = a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(8),
            |m| matches!(m, ServerWorldMsg::Hit { target, .. } if *target == a_char_id as u64),
        )
        .await;
    assert!(struck.is_some(), "the mob lands a blow");
    // Gone again, no mob hunts them: the blow alone is the fight.
    a.send_dev_despawn_enemies();
    let msgs = until_says(&mut a, "Despawned").await;
    assert!(says(&msgs, "Despawned"), "{msgs:?}");
    a.send_board(made_up, ANY_SEAT);
    let msgs = until_says(&mut a, IN_A_FIGHT).await;
    assert!(
        says(&msgs, IN_A_FIGHT) && !says(&msgs, NOTHING),
        "a made-up vehicle, asked for in a fight: {msgs:?}"
    );
}

/// The ten seconds after a blow outlive a relog. A quit is instant and a mob forgets who
/// has left, so a quit and a login were a way out of a fight and into a seat (found
/// 2026-12-24 by the readers of the vehicles merge). The refusal ends ten seconds after the
/// blow, as it would have for one who stayed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relog_is_no_way_out_of_a_fight_and_into_a_seat() {
    let h = start_both().await;
    let (a_session, a_char_id, _stale) =
        provision_client(&h.auth_url, "vehrelog", "Dodgea", "Human", "Warrior").await;
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    let token = gm_world_token(&h.auth_url, &h.db_url, "vehrelog", &a_session, a_char_id).await;
    let mut a = WorldClient::start(token, &a_session, a_char_id).await;
    a.pump_for(Duration::from_millis(400)).await;
    let made_up = VEHICLE_ID_BASE + 987_654;

    a.send_dev_spawn("Relog Poker", 1, 400.0, 1, 4.0, 30.0);
    a.wait_for(
        CHANNEL_SYSTEM,
        Duration::from_secs(8),
        |m| matches!(m, ServerWorldMsg::Hit { target, .. } if *target == a_char_id as u64),
    )
    .await
    .expect("the mob lands a blow");
    let struck = Instant::now();
    a.send_dev_despawn_enemies();
    a.pump_for(Duration::from_millis(200)).await;
    a.send_disconnect();
    a.pump_for(Duration::from_millis(300)).await;
    drop(a);

    let token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(token, &a_session, a_char_id).await;
    a.pump_for(Duration::from_millis(300)).await;
    a.send_board(made_up, ANY_SEAT);
    let msgs = until_says(&mut a, IN_A_FIGHT).await;
    let asked = struck.elapsed();
    assert!(
        asked < Duration::from_secs(9),
        "the login took {asked:?}, too slow to tell anything"
    );
    assert!(
        says(&msgs, IN_A_FIGHT) && !says(&msgs, NOTHING),
        "back {asked:?} after the blow: {:?}",
        system_lines(&msgs)
    );

    // Ten seconds from the blow it is over. (Another blow may have landed before the mob
    // was taken away, hence the second to spare.)
    while struck.elapsed() < Duration::from_millis(11_500) {
        a.send_heartbeat();
        a.pump_for(Duration::from_millis(500)).await;
    }
    a.send_board(made_up, ANY_SEAT);
    let msgs = until_says(&mut a, NOTHING).await;
    assert!(
        says(&msgs, NOTHING) && !says(&msgs, IN_A_FIGHT),
        "the fight is over: {:?}",
        system_lines(&msgs)
    );
}

/// An owner alone in a two-seat vehicle. A camp from the helm runs while the vehicle
/// holds and ends the moment the helm steers (a seat is a seat, but flying one is not
/// sitting still), and one asked for while steering never starts. And the owner lands
/// before putting the vehicle away, also after stepping to the passenger seat in the
/// air: with nobody at the helm it is still theirs to fly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_alone_camps_only_while_it_holds_and_lands_before_putting_away() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "vehsolo", "Sollo", "Human", "Warrior").await;
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    give_char_item(&h.db_url, a_char_id, "base", 0, GYRO_KEY, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    a.pump_for(Duration::from_millis(400)).await;
    let _ = collect_system(&mut a, Duration::from_millis(200)).await;
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You take the helm of your Gnomish Gyrocopter").await;
    let shown = vehicle_spawns(&msgs);
    assert_eq!(shown.len(), 1, "{msgs:?}");
    let vid = shown[0].0;
    let camp_updates = |msgs: &[ServerWorldMsg]| -> Vec<bool> {
        msgs.iter()
            .filter_map(|m| match m {
                ServerWorldMsg::CampUpdate { active, .. } => Some(*active),
                _ => None,
            })
            .collect()
    };
    let mut seq: u32 = 1;

    // At the helm, holding still: the camp begins.
    a.send_move(seq, ZERO);
    seq += 1;
    a.send_camp();
    let msgs = collect_system(&mut a, Duration::from_millis(500)).await;
    assert_eq!(
        camp_updates(&msgs),
        vec![true],
        "a camp from a seat: {msgs:?}"
    );

    // The helm climbs: the camp is over.
    a.send_move(seq, UP);
    seq += 1;
    let msgs = collect_system(&mut a, Duration::from_millis(500)).await;
    assert_eq!(
        camp_updates(&msgs),
        vec![false],
        "steering ends it: {msgs:?}"
    );

    // Asked for while climbing, none begins.
    for _ in 0..6 {
        a.send_move(seq, UP);
        seq += 1;
        a.send_camp();
        tick_one(&mut a.client, &mut a.transport);
        next_tick().await;
    }
    a.send_move(seq, ZERO);
    let msgs = collect_system(&mut a, Duration::from_millis(400)).await;
    assert!(
        camp_updates(&msgs).is_empty(),
        "no camp from a helm that flies: {msgs:?}"
    );
    let (high, _) = vehicle_position_now(&mut a, vid).await;
    assert!(high.y > GROUND + 4.0, "the gyrocopter climbed: {high:?}");

    // Past the wait, the owner steps to the passenger seat, and past it again uses the
    // key: too high, as from the helm, and the gyrocopter stays.
    a.pump_for(Duration::from_millis(2_100)).await;
    a.send_board(vid, 1);
    let msgs = collect_system(&mut a, Duration::from_millis(600)).await;
    assert_eq!(
        aboard_of(&msgs, a_char_id),
        vec![(Some(vid), 1)],
        "moved to the passenger seat: {msgs:?}"
    );
    // With nobody at the helm, nobody's Move is in the vehicle's position.
    let parked = a
        .wait_for(CHANNEL_POSITION, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::VehiclePosition { id, driver_ack: 0, .. } if *id == vid)
        })
        .await;
    assert!(
        parked.is_some(),
        "a parked vehicle acknowledges no driver's Move"
    );
    a.pump_for(Duration::from_millis(2_100)).await;
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, TOO_HIGH).await;
    assert!(says(&msgs, TOO_HIGH), "the owner lands first: {msgs:?}");
    assert!(
        !despawned(&msgs, vid) && teleports(&msgs).is_empty(),
        "the gyrocopter stays, and its owner aboard it: {msgs:?}"
    );
    let (still, _) = vehicle_position_now(&mut a, vid).await;
    assert!(
        (still.y - high.y).abs() < 0.05,
        "with nobody at the helm it hangs where it was left: {still:?}"
    );
}

/// An air vehicle nobody flies, low over the ground, comes to rest on it, however its
/// helm emptied. The owner climbs a little and steps to the passenger seat: the
/// gyrocopter comes down under them, and they get off beside a gyrocopter that stands
/// on the ground. (Only a driver who stepped straight down from the helm used to
/// settle it: left by way of another seat it hung there for as long as it stood empty.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_air_vehicle_nobody_flies_comes_to_rest_from_low() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "vehrest", "Resto", "Human", "Warrior").await;
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    give_char_item(&h.db_url, a_char_id, "base", 0, GYRO_KEY, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    a.pump_for(Duration::from_millis(400)).await;
    let _ = collect_system(&mut a, Duration::from_millis(200)).await;
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You take the helm of your Gnomish Gyrocopter").await;
    let shown = vehicle_spawns(&msgs);
    assert_eq!(shown.len(), 1, "{msgs:?}");
    let vid = shown[0].0;
    let mut seq: u32 = 1;

    // Up a little, gently: under the height a vehicle lands from.
    let gently = Vec3 {
        x: 0.0,
        y: 0.3,
        z: 0.0,
    };
    steer(&mut a, &mut seq, gently, 5).await;
    let (low, _) = vehicle_position_now(&mut a, vid).await;
    assert!(
        low.y > GROUND + 0.5 && low.y < GROUND + 2.9,
        "the gyrocopter hangs low: {low:?}"
    );

    // Past the wait, the owner steps to the passenger seat: nobody flies it now.
    a.pump_for(Duration::from_millis(2_100)).await;
    a.send_board(vid, 1);
    let msgs = collect_system(&mut a, Duration::from_millis(600)).await;
    assert_eq!(
        aboard_of(&msgs, a_char_id),
        vec![(Some(vid), 1)],
        "moved to the passenger seat: {msgs:?}"
    );
    let (rest, _) = vehicle_position_now(&mut a, vid).await;
    assert!(
        (rest.y - GROUND).abs() < 0.05,
        "with nobody at the helm and low it comes to rest; it hangs at {rest:?}"
    );
    assert!(
        (rest.x - low.x).abs() < 0.05 && (rest.z - low.z).abs() < 0.05,
        "straight down from {low:?}: {rest:?}"
    );

    // And off it, onto the ground it stands on.
    a.pump_for(Duration::from_millis(2_100)).await;
    a.send_disembark();
    let msgs = until_says(&mut a, "You step down.").await;
    assert!(says(&msgs, "You step down."), "{msgs:?}");
    let down = teleports(&msgs);
    assert!(
        down.last().is_some_and(|p| (p.y - GROUND).abs() < 0.05),
        "set down on the ground: {down:?}"
    );
    let (still, _) = vehicle_position_now(&mut a, vid).await;
    assert!(
        (still.y - GROUND).abs() < 0.05,
        "and the gyrocopter stands where it came to rest: {still:?}"
    );
}

/// A spell being cast ends where its caster goes aboard. A bar begun on the ground ran
/// on in a seat, where no blow reaches its caster to break it, and was let go the moment
/// they stepped off: now the caster and whoever drew the bar are told it is over, and the
/// release after stepping off casts nothing and costs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spell_being_cast_ends_where_its_caster_goes_aboard() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "vehcast", "Castor", "Human", "Cleric").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "vehcastw", "Watcha", "Human", "Warrior").await;
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    set_char_pos(&h.db_url, w_char_id, 3.0, 80.0).await;
    give_char_item(&h.db_url, a_char_id, "base", 0, GYRO_KEY, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let w_token = request_world_token(&h.auth_url, &w_session, w_char_id).await;
    let mut w = WorldClient::start(w_token, &w_session, w_char_id).await;
    tokio::join!(
        a.pump_for(Duration::from_millis(400)),
        w.pump_for(Duration::from_millis(400))
    );
    let _ = collect_system(&mut a, Duration::from_millis(200)).await;
    let me = a_char_id as u64;
    let cast_fails = |msgs: &[ServerWorldMsg]| -> Vec<String> {
        msgs.iter()
            .filter_map(|m| match m {
                ServerWorldMsg::CastFail { caster, reason } if *caster == me => {
                    Some(reason.clone())
                }
                _ => None,
            })
            .collect()
    };

    // The gyrocopter out, and its owner on the ground under it.
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You take the helm of your Gnomish Gyrocopter").await;
    let shown = vehicle_spawns(&msgs);
    assert_eq!(shown.len(), 1, "{msgs:?}");
    let vid = shown[0].0;
    beat(&mut [&mut w]);
    a.pump_for(Duration::from_millis(2_100)).await;
    a.send_disembark();
    let msgs = until_says(&mut a, "You step down.").await;
    assert!(says(&msgs, "You step down."), "{msgs:?}");
    beat(&mut [&mut w]);
    a.pump_for(Duration::from_millis(2_100)).await;
    beat(&mut [&mut w]);
    let _ = collect_system(&mut w, Duration::from_millis(200)).await;

    // A bar begun on the ground, and a seat taken under it.
    a.send_cast_start("Healing Light", 1.2);
    a.send_board(vid, ANY_SEAT);
    let (msgs, w_msgs) = tokio::join!(
        collect_system(&mut a, Duration::from_millis(600)),
        collect_system(&mut w, Duration::from_millis(600)),
    );
    assert!(
        !aboard_of(&msgs, a_char_id).is_empty(),
        "the caster is aboard: {msgs:?}"
    );
    assert_eq!(
        cast_fails(&msgs),
        vec![ABOARD.to_string()],
        "the caster is told the cast is over: {msgs:?}"
    );
    assert_eq!(
        cast_fails(&w_msgs).len(),
        1,
        "and so is whoever drew the bar: {w_msgs:?}"
    );

    // Off again past the wait, inside the time a finished bar may be held: the
    // release casts nothing and costs nothing.
    a.pump_for(Duration::from_millis(1_600)).await;
    beat(&mut [&mut w]);
    a.send_disembark();
    let msgs = until_says(&mut a, "You step down.").await;
    assert!(says(&msgs, "You step down."), "{msgs:?}");
    a.send_cast_spell("Healing Light", None);
    let msgs = collect_system(&mut a, Duration::from_millis(800)).await;
    assert_eq!(
        cast_fails(&msgs).len(),
        1,
        "the release of a bar carried through a seat is refused: {msgs:?}"
    );
    let spent = msgs.iter().any(
        |m| matches!(m, ServerWorldMsg::ManaUpdate { id, mp, max_mp } if *id == me && *mp < *max_mp - 0.5),
    );
    assert!(!spent, "and costs nothing: {msgs:?}");
}

/// A newcomer who arrives while someone is aboard a vehicle is shown the vehicle, then
/// the body, then the seat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newcomer_is_shown_the_vehicle_then_who_sits_on_it() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "vehnewa", "Rodda", "Human", "Warrior").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "vehnewb", "Newbo", "Human", "Warrior").await;
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    set_char_pos(&h.db_url, w_char_id, 4.0, 80.0).await;
    give_char_item(&h.db_url, a_char_id, "base", 3, FEATHER, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    a.pump_for(Duration::from_millis(400)).await;
    a.send_use_consumable_base(3);
    until_says(&mut a, "You take the helm").await;
    let w_token = request_world_token(&h.auth_url, &w_session, w_char_id).await;
    let mut w = WorldClient::start(w_token, &w_session, w_char_id).await;
    let w_msgs = collect_system(&mut w, Duration::from_millis(1_000)).await;
    let a_id = a_char_id as u64;
    let vehicle_at = w_msgs.iter().position(|m| {
        matches!(m, ServerWorldMsg::VehicleSpawn { kind, owner, .. }
            if kind == "griffon" && *owner == a_id)
    });
    let body_at = w_msgs
        .iter()
        .position(|m| matches!(m, ServerWorldMsg::EntitySpawn { id, .. } if *id == a_id));
    let seat_at = w_msgs.iter().position(|m| {
        matches!(m, ServerWorldMsg::PlayerAboard { id, vehicle: Some(_), seat: 0, .. } if *id == a_id)
    });
    assert!(
        vehicle_at.is_some() && body_at.is_some() && seat_at.is_some(),
        "the vehicle, the body and the seat are all shown: {w_msgs:?}"
    );
    assert!(
        vehicle_at < body_at && body_at < seat_at,
        "in that order: {vehicle_at:?} {body_at:?} {seat_at:?}"
    );
}

/// Three clients round a two-seat gyrocopter: its owner at the helm, a passenger, and a
/// third on the ground. Returns (harness, owner, passenger, third, their ids in that
/// order, the vehicle's id); the passenger carries a loaf at base slot 0 and the third
/// stands 12 m off, out of reach.
async fn gyrocopter_with_a_passenger(
    names: [&str; 3],
) -> (
    Harness,
    WorldClient,
    WorldClient,
    WorldClient,
    [i64; 3],
    u64,
) {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, names[0], "Pilota", "Human", "Warrior").await;
    let (p_session, p_char_id, _) =
        provision_client(&h.auth_url, names[1], "Passo", "Human", "Cleric").await;
    let (c_session, c_char_id, _) =
        provision_client(&h.auth_url, names[2], "Thirdo", "Human", "Warrior").await;
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    set_char_pos(&h.db_url, p_char_id, 2.5, 80.0).await;
    set_char_pos(&h.db_url, c_char_id, -12.0, 80.0).await;
    give_char_item(&h.db_url, a_char_id, "base", 0, GYRO_KEY, 1).await;
    give_char_item(&h.db_url, p_char_id, "base", 0, BREAD, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let p_token = request_world_token(&h.auth_url, &p_session, p_char_id).await;
    let mut p = WorldClient::start(p_token, &p_session, p_char_id).await;
    let c_token = request_world_token(&h.auth_url, &c_session, c_char_id).await;
    let mut c = WorldClient::start(c_token, &c_session, c_char_id).await;
    pump_all_for(&mut [&mut a, &mut p, &mut c], Duration::from_millis(400)).await;
    let _ = tokio::join!(
        collect_system(&mut a, Duration::from_millis(200)),
        collect_system(&mut p, Duration::from_millis(200)),
        collect_system(&mut c, Duration::from_millis(200)),
    );

    // The key: a gyrocopter where its owner stands, shown to all three.
    a.send_use_consumable_base(0);
    let (a_msgs, p_msgs, c_msgs) = tokio::join!(
        until_says(&mut a, "You take the helm of your Gnomish Gyrocopter"),
        collect_system(&mut p, Duration::from_millis(1_000)),
        collect_system(&mut c, Duration::from_millis(1_000)),
    );
    let shown = vehicle_spawns(&p_msgs);
    assert_eq!(shown.len(), 1, "the gyrocopter is shown: {p_msgs:?}");
    let vid = shown[0].0;
    assert_eq!(shown[0].1, "gyrocopter");
    assert_eq!(vehicle_spawns(&c_msgs), shown);
    assert_eq!(aboard_of(&a_msgs, a_char_id), vec![(Some(vid), 0)]);

    // From 12 m off, no seat, and the line a vehicle that is not there gets.
    c.send_board(vid, ANY_SEAT);
    let msgs = until_says(&mut c, NOTHING).await;
    assert!(says(&msgs, NOTHING), "out of reach: {msgs:?}");
    assert!(aboard_of(&msgs, c_char_id).is_empty(), "{msgs:?}");

    // The passenger asks for any seat and is given the passenger's; the owner and the
    // third are told who sits where.
    p.send_board(vid, ANY_SEAT);
    let (p_msgs, a_msgs, c_msgs) = tokio::join!(
        until_says(&mut p, "You board the Gnomish Gyrocopter."),
        collect_system(&mut a, Duration::from_millis(1_000)),
        collect_system(&mut c, Duration::from_millis(1_000)),
    );
    assert_eq!(aboard_of(&p_msgs, p_char_id), vec![(Some(vid), 1)]);
    assert_eq!(aboard_of(&a_msgs, p_char_id), vec![(Some(vid), 1)]);
    assert_eq!(aboard_of(&c_msgs, p_char_id), vec![(Some(vid), 1)]);
    (h, a, p, c, [a_char_id, p_char_id, c_char_id], vid)
}

/// Anyone in reach may take a free seat, and only a free one; a passenger steers
/// nothing, drops nothing, casts nothing, and cannot get off in the air; when the
/// owner leaves the world the vehicle ends and the passenger is set down on the ground
/// under it, unhurt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_passenger_rides_and_is_set_down_when_the_owner_leaves() {
    let (h, mut a, mut p, mut c, [a_char_id, p_char_id, c_char_id], vid) =
        gyrocopter_with_a_passenger(["vehgyra", "vehgyrp", "vehgyrc"]).await;

    // The third walks up: the helm is taken, the gyrocopter is full, it has no sixth
    // seat, and a made-up vehicle is nothing.
    let mut cseq: u32 = 1;
    walk_east(&mut c, &mut cseq, 9.0).await;
    for (seat, line) in [
        (0, "That seat is taken."),
        (ANY_SEAT, "It is full."),
        (5, "There is no such seat."),
    ] {
        c.send_board(vid, seat);
        let msgs = until_says(&mut c, line).await;
        assert!(says(&msgs, line), "seat {seat}: {msgs:?}");
        assert!(aboard_of(&msgs, c_char_id).is_empty(), "{msgs:?}");
        beat(&mut [&mut a, &mut p]);
    }
    // A made-up vehicle gets the line the real one got from 12 m off, and from a seat
    // any other id gets the seat's line: nothing a Board answers tells a vehicle that
    // is out there from one that is not.
    c.send_board(VEHICLE_ID_BASE + 987_654, ANY_SEAT);
    let msgs = until_says(&mut c, NOTHING).await;
    assert!(says(&msgs, NOTHING), "a made-up vehicle: {msgs:?}");
    p.send_board(VEHICLE_ID_BASE + 987_654, ANY_SEAT);
    let msgs = until_says(&mut p, ABOARD).await;
    assert!(
        says(&msgs, ABOARD) && !says(&msgs, NOTHING),
        "a made-up vehicle, asked for from a seat: {msgs:?}"
    );
    beat(&mut [&mut a, &mut c]);

    // Aboard: nothing dropped, nothing cast, and a passenger's Moves steer nothing.
    p.send_drop_item("base", 0, 1);
    let msgs = until_says(&mut p, ABOARD).await;
    assert!(says(&msgs, ABOARD), "a drop from a seat: {msgs:?}");
    assert!(
        !msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::InventoryDelta { .. })),
        "the loaf stays: {msgs:?}"
    );
    p.send_cast_spell("Smite", Some(c_char_id as u64));
    let refused = p
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::CastFail { caster, reason }
                if *caster == p_char_id as u64 && reason == ABOARD)
        })
        .await;
    assert!(refused.is_some(), "a cast from a seat is refused");
    beat(&mut [&mut a, &mut c]);
    let (before, _) = vehicle_position_now(&mut p, vid).await;
    let mut pseq: u32 = 1;
    steer(&mut p, &mut pseq, UP, 10).await;
    let (after, _) = vehicle_position_now(&mut p, vid).await;
    assert!(
        (after.y - before.y).abs() < 0.01 && (after.x - before.x).abs() < 0.01,
        "a passenger flies nothing: {before:?} to {after:?}"
    );

    // The owner flies it up: 18 m/s for ten ticks is 9 m, and the passenger goes too.
    beat(&mut [&mut c]);
    let mut seq: u32 = 1;
    steer(&mut a, &mut seq, UP, 10).await;
    let (high, _) = vehicle_position_now(&mut p, vid).await;
    assert!((high.y - GROUND - 9.0).abs() < 1.0, "flew up 9 m: {high:?}");

    // No getting off up here.
    p.send_disembark();
    let msgs = until_says(&mut p, "You are too high").await;
    assert!(
        aboard_of(&msgs, p_char_id).is_empty() && teleports(&msgs).is_empty(),
        "still aboard: {msgs:?}"
    );

    // The owner quits in the air: the vehicle ends, and the passenger is set down on
    // the ground under it, told why, and unhurt.
    beat(&mut [&mut c]);
    a.send_disconnect();
    let (msgs, c_msgs, ()) = tokio::join!(
        until_says(&mut p, "The Gnomish Gyrocopter's owner has left"),
        collect_system(&mut c, Duration::from_millis(1_500)),
        a.pump_for(Duration::from_millis(300)),
    );
    assert!(
        says(
            &msgs,
            "The Gnomish Gyrocopter's owner has left, and you are set down."
        ),
        "{msgs:?}"
    );
    assert_eq!(aboard_of(&msgs, p_char_id), vec![(None, 0)]);
    assert_eq!(
        aboard_of(&c_msgs, p_char_id),
        vec![(None, 0)],
        "and the third sees them on foot: {c_msgs:?}"
    );
    assert!(despawned(&msgs, vid) && despawned(&c_msgs, vid));
    assert!(!says(&msgs, "You hit the ground hard"), "unhurt: {msgs:?}");
    let put = teleports(&msgs);
    assert!(
        put.len() == 1
            && (put[0].y - GROUND).abs() < 0.05
            && put[0].x.abs() < 0.5
            && (put[0].z - 80.0).abs() < 0.5,
        "set down on the ground under the vehicle: {put:?}"
    );
    p.pump_for(Duration::from_millis(400)).await;
    let landed = own_position_now(&mut p, p_char_id).await;
    assert!(
        (landed.y - GROUND).abs() < 0.05,
        "on the ground: {landed:?}"
    );

    // And the owner was saved on the ground, not 9 m up in a seat.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, y, _) = saved_char_pos(&h.db_url, a_char_id).await;
    assert!(
        (y - GROUND).abs() < 0.05,
        "the owner is saved on the ground: y = {y}"
    );
}

/// A passenger who quits in the air is saved on the ground under the vehicle, never in
/// their seat, and the seat is free for the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_passenger_who_quits_in_the_air_is_saved_on_the_ground() {
    let (h, mut a, mut p, mut c, [_, p_char_id, c_char_id], vid) =
        gyrocopter_with_a_passenger(["vehquia", "vehquip", "vehquic"]).await;
    let mut seq: u32 = 1;
    steer(&mut a, &mut seq, UP, 20).await;
    let (high, _) = vehicle_position_now(&mut a, vid).await;
    assert!(high.y > GROUND + 15.0, "18 m up: {high:?}");
    beat(&mut [&mut c]);

    p.send_disconnect();
    p.pump_for(Duration::from_millis(300)).await;
    a.pump_for(Duration::from_millis(500)).await;
    let (x, y, z) = saved_char_pos(&h.db_url, p_char_id).await;
    assert!(
        (y - GROUND).abs() < 0.05 && x.abs() < 0.5 && (z - 80.0).abs() < 0.5,
        "saved on the ground under the vehicle: ({x}, {y}, {z})"
    );

    // Down again, and the third takes the seat the passenger left.
    steer(&mut a, &mut seq, DOWN, 30).await;
    let mut cseq: u32 = 1;
    walk_east(&mut c, &mut cseq, 9.0).await;
    beat(&mut [&mut a]);
    c.send_board(vid, ANY_SEAT);
    let msgs = until_says(&mut c, "You board the Gnomish Gyrocopter.").await;
    assert_eq!(
        aboard_of(&msgs, c_char_id),
        vec![(Some(vid), 1)],
        "the seat is free again: {msgs:?}"
    );
}

/// Every server move of a body takes it off its vehicle: an Evacuate cast by a
/// group-mate on the ground carries a rider to the town, on foot, and the griffon left
/// with nobody on it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_port_takes_a_rider_off_their_vehicle() {
    let h = start_both().await;
    let (a_session, a_char_id, a_token) =
        provision_client(&h.auth_url, "vehporta", "Evalyn", "Human", "Druid").await;
    let (b_session, b_char_id, b_token) =
        provision_client(&h.auth_url, "vehportb", "Mateo", "Human", "Warrior").await;
    set_char_level(&h.db_url, a_char_id, 16).await;
    // By the middle of the plate, with no camp within 300 m.
    set_char_pos(&h.db_url, a_char_id, -15.0, 0.0).await;
    set_char_pos(&h.db_url, b_char_id, -20.0, 0.0).await;
    give_char_item(&h.db_url, b_char_id, "base", 0, FEATHER, 1).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let mut b = WorldClient::start(b_token, &b_session, b_char_id).await;
    pump_all_for(&mut [&mut a, &mut b], Duration::from_millis(300)).await;
    a.send_group_invite("Mateo");
    pump_all_for(&mut [&mut a, &mut b], Duration::from_millis(300)).await;
    b.send_group_accept(a_char_id as u64);
    pump_all_for(&mut [&mut a, &mut b], Duration::from_millis(400)).await;

    b.send_use_consumable_base(0);
    let (msgs, _) = tokio::join!(
        until_says(&mut b, "You take the helm of your Griffon"),
        collect_system(&mut a, Duration::from_millis(600)),
    );
    let vid = vehicle_spawns(&msgs)[0].0;
    let mut bseq: u32 = 1;
    steer(&mut b, &mut bseq, UP, 5).await;
    let (up, _) = vehicle_position_now(&mut b, vid).await;
    assert!(up.y > GROUND + 3.0, "in the air: {up:?}");

    a.send_cast_start("Evacuate", 5.0);
    pump_all_for(&mut [&mut a, &mut b], Duration::from_millis(5_200)).await;
    let _ = collect_system(&mut b, Duration::from_millis(100)).await;
    a.send_cast_spell("Evacuate", None);
    let (msgs, _) = tokio::join!(
        collect_system(&mut b, Duration::from_millis(1_500)),
        collect_system(&mut a, Duration::from_millis(1_500)),
    );
    let put = teleports(&msgs);
    let town = projectdawn_server::world::STARTER_SPAWN;
    assert!(
        put.len() == 1 && (put[0].x - town.x).abs() < 1.0 && (put[0].z - town.z).abs() < 1.0,
        "carried to the town's market: {msgs:?}"
    );
    assert_eq!(
        aboard_of(&msgs, b_char_id),
        vec![(None, 0)],
        "and off the griffon: {msgs:?}"
    );
    assert!(despawned(&msgs, vid), "the empty griffon goes: {msgs:?}");
    // On foot on the server's word: a Position of their own again, on the ground, and
    // an up Move lifts nobody.
    steer(&mut b, &mut bseq, UP, 10).await;
    let here = own_position_now(&mut b, b_char_id).await;
    assert!(
        (here.y - GROUND).abs() < 0.05
            && (here.x - town.x).abs() < 1.0
            && (here.z - town.z).abs() < 1.0,
        "standing in the market: {here:?}"
    );
}

/// Nothing is earned from a seat: grouped with a partner who kills a mob on the
/// ground right under them, someone aboard takes no XP share while the partner is paid.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_aboard_takes_an_xp_share() {
    let h = start_both().await;
    let (a_session, a_char_id, _stale) =
        provision_client(&h.auth_url, "vehsharea", "Sharer", "Human", "Cleric").await;
    let (b_session, b_char_id, b_token) =
        provision_client(&h.auth_url, "vehshareb", "Farmate", "Human", "Warrior").await;
    let pool = projectdawn_server::db::open(&h.db_url)
        .await
        .expect("open pool");
    projectdawn_server::db::set_account_gm(&pool, "vehsharea", true)
        .await
        .expect("set is_gm");
    set_char_pos(&h.db_url, b_char_id, 0.0, 0.0).await;
    give_char_item(&h.db_url, a_char_id, "base", 0, FEATHER, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let mut b = WorldClient::start(b_token, &b_session, b_char_id).await;
    pump_all_for(&mut [&mut a, &mut b], Duration::from_millis(300)).await;
    a.send_group_invite("Farmate");
    pump_all_for(&mut [&mut a, &mut b], Duration::from_millis(300)).await;
    b.send_group_accept(a_char_id as u64);
    pump_all_for(&mut [&mut a, &mut b], Duration::from_millis(400)).await;

    // A 5 HP dummy 3 m in front of A (at the origin, yaw 0 facing -z, so at z = -3);
    // B walks into melee reach of it on the server's word.
    a.send_dev_spawn("Charm Dummy", 1, 5.0, 0, 0.0, 0.0);
    let spawn = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == "Charm Dummy")
        })
        .await
        .expect("the dummy spawns");
    let ServerWorldMsg::EnemySpawn { id: dummy, .. } = spawn else {
        unreachable!()
    };
    let mut bseq: u32 = 1;
    walk_until_within(
        &mut b,
        &mut bseq,
        b_char_id,
        ZERO,
        Vec3 {
            x: 0.0,
            y: 0.0,
            z: -3.0,
        },
        1.5,
    )
    .await;

    // A takes the griffon up over the fight.
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You take the helm of your Griffon").await;
    let vid = vehicle_spawns(&msgs)[0].0;
    let mut aseq: u32 = 1;
    steer(&mut a, &mut aseq, UP, 10).await;
    let (up, _) = vehicle_position_now(&mut a, vid).await;
    assert!(up.y > GROUND + 5.0, "A is in the air: {up:?}");

    // B kills the dummy with its fists; A pumps meanwhile.
    let mut a_msgs: Vec<ServerWorldMsg> = Vec::new();
    let mut b_msgs: Vec<ServerWorldMsg> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut died = false;
    while Instant::now() < deadline {
        if !died {
            b.send_attack(dummy, "", false, DamageType::Physical);
        }
        b_msgs.extend(b.collect_for(Duration::from_millis(300)).await);
        a_msgs.extend(a.collect_for(Duration::from_millis(100)).await);
        if b_msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::EntityDied { id } if *id == dummy))
        {
            died = true;
            // (The join seeds an XpGained of 0; the kill's share is more.)
            if b_msgs
                .iter()
                .any(|m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0))
            {
                break;
            }
        }
    }
    assert!(died, "B kills the dummy: {b_msgs:?}");
    assert!(
        b_msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0)),
        "the partner on the ground is paid: {b_msgs:?}"
    );
    a_msgs.extend(a.collect_for(Duration::from_secs(1)).await);
    assert!(
        !a_msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0)),
        "nothing is earned from a seat: {a_msgs:?}"
    );
}

/// A pet does nothing for an owner nothing can reach. A Necromancer leaves a skeleton on
/// guard and takes a seat on a griffon; a mob comes for the skeleton and hits it, and
/// the skeleton does not hit back, for as long as its owner sits there. (It did: it took
/// the mob for its target the moment it was hit, its damage was written down to the
/// owner, and an owner who stepped off before the last blow was paid for a kill no mob
/// could answer.) On the ground again, the owner's skeleton fights for them as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pet_left_on_guard_fights_nobody_while_its_owner_is_aboard() {
    let h = start_both().await;
    let (a_session, a_char_id, _stale) =
        provision_client(&h.auth_url, "vehguard", "Wardell", "Human", "Necromancer").await;
    // Summon Skeleton requires level 6.
    set_char_level(&h.db_url, a_char_id, 6).await;
    let pool = projectdawn_server::db::open(&h.db_url)
        .await
        .expect("open pool");
    projectdawn_server::db::set_account_gm(&pool, "vehguard", true)
        .await
        .expect("set is_gm");
    give_char_item(&h.db_url, a_char_id, "base", 0, FEATHER, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;

    // Summon in peace, and leave the skeleton on guard.
    a.send_cast_start("Summon Skeleton", 3.0);
    a.pump_for(Duration::from_millis(3100)).await;
    a.send_cast_spell("Summon Skeleton", None);
    let pet = match a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::PetSpawn { owner, .. } if *owner == a_char_id as u64),
        )
        .await
        .expect("the skeleton spawns")
    {
        ServerWorldMsg::PetSpawn { id, .. } => id,
        _ => unreachable!(),
    };
    a.send_pet_command(protocol::world::pet_command::GUARD, None);
    // (Past the cast's own lockout on boarding: a summon is no fight, but it is a cast.)
    a.pump_for(Duration::from_millis(500)).await;

    // The owner takes a seat. On the ground or over it, nothing reaches them there.
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You take the helm of your Griffon").await;
    assert!(
        !vehicle_spawns(&msgs).is_empty(),
        "the griffon is under its owner: {msgs:?}"
    );

    // A mob that notices from 30 m and hits for 1 comes for the only thing it can see.
    a.send_dev_spawn("Pet Poker", 3, 400.0, 1, 4.0, 30.0);
    let mob = match a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == "Pet Poker"),
        )
        .await
        .expect("the mob spawns")
    {
        ServerWorldMsg::EnemySpawn { id, .. } => id,
        _ => unreachable!(),
    };
    let poked = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(10), |m| {
            matches!(m, ServerWorldMsg::Hit { attacker, target, .. }
                if *attacker == mob && *target == pet)
        })
        .await;
    assert!(poked.is_some(), "the mob hits the skeleton");
    // Six seconds of it: the skeleton lands nothing, and the mob is not hurt.
    let fight = a.collect_for(Duration::from_secs(6)).await;
    let hits_back = |msgs: &[ServerWorldMsg]| {
        msgs.iter().any(|m| {
            matches!(m, ServerWorldMsg::Hit { attacker, target, .. }
                if *attacker == pet && *target == mob)
        })
    };
    assert!(
        fight
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::Hit { attacker, target, .. }
            if *attacker == mob && *target == pet)),
        "the mob goes on hitting it: {fight:?}"
    );
    assert!(
        !hits_back(&fight),
        "the skeleton fought for an owner no mob could reach"
    );
    assert!(
        !fight.iter().any(
            |m| matches!(m, ServerWorldMsg::HealthUpdate { id, hp, max_hp }
            if *id == mob && hp < max_hp)
        ),
        "the mob was hurt with the owner aboard"
    );

    // Off the griffon, the owner is in the fight, and their skeleton is too.
    a.send_disembark();
    let back = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(12), |m| {
            matches!(m, ServerWorldMsg::Hit { attacker, target, .. }
                if *attacker == pet && *target == mob)
        })
        .await;
    assert!(
        back.is_some(),
        "on the ground again, the skeleton hits back"
    );
}

/// A burst of vehicle requests is one request, and a deed that found no place for its
/// vehicle waits before the next is looked for. Six oars used at once, inland, are told
/// once that there is no water (they were told six times, six places looked for in one
/// tick); the next, straight after, waits; half a second on it is looked for again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_burst_of_vehicle_requests_is_one_and_a_refused_summon_waits() {
    const NO_WATER: &str = "There is no water here to float your Rowboat";
    const WAIT: &str = "You must wait a moment.";
    let h = start_both().await;
    let (session, char_id, _) =
        provision_client(&h.auth_url, "vehburst", "Bursta", "Human", "Warrior").await;
    give_char_item(&h.db_url, char_id, "base", 0, OAR, 1).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;
    c.pump_for(Duration::from_millis(400)).await;
    let count = |msgs: &[ServerWorldMsg], prefix: &str| {
        system_lines(msgs)
            .iter()
            .filter(|l| l.starts_with(prefix))
            .count()
    };

    for _ in 0..6 {
        c.send_use_consumable_base(0);
    }
    let msgs = c.collect_for(Duration::from_millis(350)).await;
    assert_eq!(
        count(&msgs, NO_WATER),
        1,
        "a place was looked for once: {:?}",
        system_lines(&msgs)
    );
    // (Six sent together are carried out two a tick, `budgets::BOOKS_PER_TICK`,
    // and each two are one request: three ticks, or four where they came in two.)
    assert!(
        (2..=3).contains(&count(&msgs, WAIT)),
        "each tick's are one: {:?}",
        system_lines(&msgs)
    );

    // Straight after a refusal the next deed waits, and a moment later it is looked for.
    c.pump_for(Duration::from_millis(600)).await;
    c.send_use_consumable_base(0);
    let msgs = c.collect_for(Duration::from_millis(150)).await;
    assert_eq!(count(&msgs, NO_WATER), 1, "{:?}", system_lines(&msgs));
    c.send_use_consumable_base(0);
    let msgs = c.collect_for(Duration::from_millis(150)).await;
    assert!(
        count(&msgs, NO_WATER) == 0 && count(&msgs, WAIT) == 1,
        "a deed just refused waits: {:?}",
        system_lines(&msgs)
    );
    c.pump_for(Duration::from_millis(600)).await;
    c.send_use_consumable_base(0);
    let msgs = c.collect_for(Duration::from_millis(150)).await;
    assert_eq!(
        count(&msgs, NO_WATER),
        1,
        "half a second on it is looked for again: {:?}",
        system_lines(&msgs)
    );
}

const LAKE_Z: f32 = 100.0;
const LAKE_LEVEL: f32 = 9.0;
/// How far under the surface a rowboat's base rides (its `draft` in vehicles.toml).
const ROWBOAT_DRAFT: f32 = 0.3;

/// A lake for a boat: a plate 400 m wide at the town's level with a basin dug north of
/// the town (its middle at x = 0, z = 100; 6 m deep, 24 m by 80 m across its bed, banks
/// that fall 6 m in 8 on every side), under water whose surface is a metre below the
/// plate. The water's edge is 18.7 m from the middle to the west and the east.
fn boat_lake() -> Terrain {
    const CELLS: usize = 100;
    const CELL: f32 = 4.0;
    let n = CELLS + 1;
    let mut heights = Vec::with_capacity(n * n);
    for iz in 0..n {
        for ix in 0..n {
            let x = (ix as f32 - CELLS as f32 / 2.0) * CELL;
            let z = (iz as f32 - CELLS as f32 / 2.0) * CELL;
            let fx = ((20.0 - x.abs()) / 8.0).clamp(0.0, 1.0);
            let fz = ((48.0 - (z - LAKE_Z).abs()) / 8.0).clamp(0.0, 1.0);
            heights.push(GROUND - 6.0 * fx * fz);
        }
    }
    let waters = Waters::new(vec![Water {
        name: "the boat lake".into(),
        center: [0.0, LAKE_Z],
        level: LAKE_LEVEL,
        radius: 30.0,
    }])
    .expect("a valid lake");
    Terrain::from_heights(CELLS, CELL, [0.0; 3], 0.0, heights)
        .expect("a valid plate")
        .with_waters(Arc::new(waters))
}

/// The oar launches a rowboat on the water beside its owner (inland it launches
/// nothing), the owner at the helm; a swimmer beside it climbs in; a climb in the helm's
/// Moves lifts no boat and a pull rows it across the lake at the height of the water;
/// the passenger climbs out into the water where the boat is, afloat and unhurt; the
/// oar puts the boat away and leaves its owner afloat the same; a swimmer's griffon
/// feather summons nothing (only a boat is boarded from the water); an owner diving on
/// the bed, too deep for a hull at the surface to be in reach, is told to come up first
/// and launches it from the surface; and an owner who quits at the helm is saved in the
/// water where the boat lay, the boat gone with them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rowboat_is_launched_rowed_and_left_into_the_water() {
    let h = start_with_terrain(boat_lake()).await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "boatowna", "Rowwa", "Human", "Warrior").await;
    let (p_session, p_char_id, _) =
        provision_client(&h.auth_url, "boatpass", "Paddo", "Human", "Warrior").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "boatwatc", "Wadda", "Human", "Warrior").await;
    // The owner and the passenger a step from the water's edge on the west bank, the
    // watcher 20 m inland; the owner and the watcher each hold an oar.
    set_char_pos(&h.db_url, a_char_id, -19.5, LAKE_Z).await;
    set_char_pos(&h.db_url, p_char_id, -19.5, LAKE_Z + 3.5).await;
    set_char_pos(&h.db_url, w_char_id, -40.0, LAKE_Z).await;
    give_char_item(&h.db_url, a_char_id, "base", 0, OAR, 1).await;
    give_char_item(&h.db_url, w_char_id, "base", 0, OAR, 1).await;
    // The passenger holds a griffon's feather: of no use from the water.
    give_char_item(&h.db_url, p_char_id, "base", 0, FEATHER, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let p_token = request_world_token(&h.auth_url, &p_session, p_char_id).await;
    let mut p = WorldClient::start(p_token, &p_session, p_char_id).await;
    let w_token = request_world_token(&h.auth_url, &w_session, w_char_id).await;
    let mut w = WorldClient::start(w_token, &w_session, w_char_id).await;
    pump_all_for(&mut [&mut a, &mut p, &mut w], Duration::from_millis(400)).await;
    let _ = tokio::join!(
        collect_system(&mut a, Duration::from_millis(200)),
        collect_system(&mut p, Duration::from_millis(200)),
        collect_system(&mut w, Duration::from_millis(200)),
    );
    let afloat = LAKE_LEVEL - FLOAT_DRAFT;

    // Inland there is nothing to float a boat on, and the oar launches nothing.
    w.send_use_consumable_base(0);
    let msgs = until_says(&mut w, "There is no water here to float your Rowboat").await;
    assert!(
        says(&msgs, "There is no water here to float your Rowboat"),
        "told why: {msgs:?}"
    );
    assert!(vehicle_spawns(&msgs).is_empty(), "{msgs:?}");
    assert!(aboard_of(&msgs, w_char_id).is_empty(), "{msgs:?}");

    // At the water's edge: the boat is on the water beside its owner, who has the helm;
    // everyone in view is shown it.
    beat(&mut [&mut p, &mut w]);
    a.send_use_consumable_base(0);
    let (a_msgs, p_msgs, w_msgs) = tokio::join!(
        until_says(&mut a, "You take the helm of your Rowboat"),
        collect_system(&mut p, Duration::from_millis(1_000)),
        collect_system(&mut w, Duration::from_millis(1_000)),
    );
    let shown = vehicle_spawns(&a_msgs);
    assert_eq!(shown.len(), 1, "one boat shown to its owner: {a_msgs:?}");
    let (vid, kind, owner) = shown[0].clone();
    assert_eq!((kind.as_str(), owner), ("rowboat", a_char_id as u64));
    assert_eq!(vehicle_spawns(&p_msgs), shown, "and to the one beside them");
    assert_eq!(vehicle_spawns(&w_msgs), shown, "and to the watcher");
    assert_eq!(aboard_of(&a_msgs, a_char_id), vec![(Some(vid), 0)]);
    let (berth, _) = vehicle_position_now(&mut a, vid).await;
    assert!(
        (berth.y - (LAKE_LEVEL - ROWBOAT_DRAFT)).abs() < 0.01,
        "riding with its base its draft under the surface: {berth:?}"
    );
    assert!(
        berth.x > -19.0 && berth.x < -12.0 && (berth.z - LAKE_Z).abs() < 6.5,
        "on the water beside its owner: {berth:?}"
    );

    // The one beside it wades in until they swim, and climbs in from the water.
    let mut pseq: u32 = 1;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut at = own_position_now(&mut p, p_char_id).await;
    while at.y > afloat + 0.05 {
        assert!(Instant::now() < deadline, "never afloat: {at:?}");
        steer(&mut p, &mut pseq, EAST, 4).await;
        at = own_position_now(&mut p, p_char_id).await;
    }
    beat(&mut [&mut a, &mut w]);
    p.send_board(vid, ANY_SEAT);
    let (p_msgs, a_msgs) = tokio::join!(
        until_says(&mut p, "You board the Rowboat."),
        collect_system(&mut a, Duration::from_millis(1_000)),
    );
    assert_eq!(aboard_of(&p_msgs, p_char_id), vec![(Some(vid), 1)]);
    assert_eq!(aboard_of(&a_msgs, p_char_id), vec![(Some(vid), 1)]);

    // A climb in the helm's Moves lifts no boat.
    let mut aseq: u32 = 1;
    steer(&mut a, &mut aseq, UP, 10).await;
    let (still, _) = vehicle_position_now(&mut a, vid).await;
    assert!(
        (still.y - berth.y).abs() < 0.01
            && (still.x - berth.x).abs() < 0.05
            && (still.z - berth.z).abs() < 0.05,
        "a boat has no up: {still:?} from {berth:?}"
    );
    // A pull east rows it out over the deep water: 6 m/s for forty ticks is 12 m.
    beat(&mut [&mut p, &mut w]);
    steer(&mut a, &mut aseq, EAST, 40).await;
    let (out, _) = vehicle_position_now(&mut a, vid).await;
    assert!(
        out.x > berth.x + 9.0 && out.x < berth.x + 12.5,
        "rowed east at the boat's speed: {out:?} from {berth:?}"
    );
    assert!(
        (out.y - berth.y).abs() < 0.01,
        "at the height of the water: {out:?}"
    );

    // The passenger climbs out: into the water where the boat is, afloat and unhurt.
    beat(&mut [&mut w]);
    p.send_disembark();
    let (p_msgs, a_msgs) = tokio::join!(
        until_says(&mut p, "You climb out into the water."),
        collect_system(&mut a, Duration::from_millis(1_000)),
    );
    assert!(says(&p_msgs, "You climb out into the water."), "{p_msgs:?}");
    assert_eq!(aboard_of(&p_msgs, p_char_id), vec![(None, 0)]);
    assert_eq!(aboard_of(&a_msgs, p_char_id), vec![(None, 0)]);
    let put = teleports(&p_msgs);
    assert!(
        put.len() == 1
            && (put[0].y - afloat).abs() < 0.02
            && (put[0].x - out.x).abs() < 0.5
            && (put[0].z - out.z).abs() < 0.5,
        "put in the water where the boat is: {put:?} by {out:?}"
    );
    assert!(!says(&p_msgs, "You hit the ground hard"), "{p_msgs:?}");
    p.pump_for(Duration::from_millis(400)).await;
    let swimming = own_position_now(&mut p, p_char_id).await;
    assert!(
        (swimming.y - afloat).abs() < 0.05,
        "afloat beside the boat: {swimming:?}"
    );

    // The oar again: the boat is put away, its owner left afloat where it lay, and the
    // others see it go.
    beat(&mut [&mut p]);
    a.send_use_consumable_base(0);
    let (a_msgs, w_msgs) = tokio::join!(
        until_says(&mut a, "You put your Rowboat away."),
        collect_system(&mut w, Duration::from_millis(1_000)),
    );
    assert_eq!(aboard_of(&a_msgs, a_char_id), vec![(None, 0)]);
    assert!(
        despawned(&a_msgs, vid) && despawned(&w_msgs, vid),
        "the boat goes: {a_msgs:?} {w_msgs:?}"
    );
    let put = teleports(&a_msgs);
    assert!(
        put.len() == 1 && (put[0].y - afloat).abs() < 0.02 && (put[0].x - out.x).abs() < 0.5,
        "left afloat where the boat lay: {put:?}"
    );
    assert!(!says(&a_msgs, "You hit the ground hard"), "{a_msgs:?}");

    // Afloat, the owner launches it again (a moment later: the wait between changes),
    // and it comes up round them.
    pump_all_for(&mut [&mut a, &mut p, &mut w], Duration::from_millis(2_300)).await;
    let _ = tokio::join!(
        collect_system(&mut a, Duration::from_millis(100)),
        collect_system(&mut w, Duration::from_millis(100)),
    );
    // The passenger, still afloat, uses their griffon's feather: nothing but a boat is
    // boarded from the water, and they are told so.
    beat(&mut [&mut a, &mut w]);
    p.send_use_consumable_base(0);
    let p_msgs = until_says(&mut p, "You cannot board from the water.").await;
    assert!(
        says(&p_msgs, "You cannot board from the water."),
        "a swimmer's flier is refused for the water: {p_msgs:?}"
    );
    assert!(vehicle_spawns(&p_msgs).is_empty(), "{p_msgs:?}");
    assert!(aboard_of(&p_msgs, p_char_id).is_empty(), "{p_msgs:?}");
    // The owner dives to the bed (4 m under the floating height, 4.7 m under the hull's
    // base: past the oar's reach of 4): the oar launches nothing, and they are told to
    // come up, not to find water. Then they swim up again.
    steer(&mut a, &mut aseq, DOWN, 60).await;
    let under = own_position_now(&mut a, a_char_id).await;
    assert!(under.y < afloat - 3.5, "dived to the bed: {under:?}");
    beat(&mut [&mut p, &mut w]);
    a.send_use_consumable_base(0);
    let a_msgs = until_says(&mut a, "Come up to the surface first.").await;
    assert!(
        says(&a_msgs, "Come up to the surface first."),
        "a diver is told to come up: {a_msgs:?}"
    );
    assert!(vehicle_spawns(&a_msgs).is_empty(), "{a_msgs:?}");
    steer(&mut a, &mut aseq, UP, 60).await;
    let up = own_position_now(&mut a, a_char_id).await;
    assert!((up.y - afloat).abs() < 0.05, "back at the surface: {up:?}");
    beat(&mut [&mut p, &mut w]);
    a.send_use_consumable_base(0);
    let (a_msgs, w_msgs) = tokio::join!(
        until_says(&mut a, "You take the helm of your Rowboat"),
        collect_system(&mut w, Duration::from_millis(1_000)),
    );
    let again = vehicle_spawns(&a_msgs);
    assert_eq!(again.len(), 1, "launched from the water: {a_msgs:?}");
    let vid2 = again[0].0;
    assert_ne!(vid2, vid, "a new boat");
    assert_eq!(vehicle_spawns(&w_msgs), again);
    let (round, _) = vehicle_position_now(&mut a, vid2).await;
    assert!(
        (round.x - out.x).abs() < 2.0 && (round.y - berth.y).abs() < 0.01,
        "round the swimmer: {round:?} by {out:?}"
    );

    // The owner quits at the helm: saved in the water where the boat lay, and the boat
    // is gone with them.
    beat(&mut [&mut p]);
    a.send_disconnect();
    let (w_msgs, ()) = tokio::join!(
        collect_system(&mut w, Duration::from_millis(1_500)),
        a.pump_for(Duration::from_millis(300)),
    );
    assert!(
        despawned(&w_msgs, vid2),
        "the boat goes with its owner: {w_msgs:?}"
    );
    let (x, y, z) = saved_char_pos(&h.db_url, a_char_id).await;
    assert!(
        (y - afloat).abs() < 0.05 && (x - round.x).abs() < 0.5 && (z - round.z).abs() < 0.5,
        "saved afloat where the boat lay: ({x}, {y}, {z}) by {round:?}"
    );
}
