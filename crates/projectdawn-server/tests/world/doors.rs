//! Doors (the client repo's docs/design/interiors_and_doors.md): the server's own,
//! so what a client believes about a door changes nothing. Each test boots a server
//! on the flat plate with one house on the row z = 100, ten metres square, its door
//! in the west wall at x = 10. None of these pass on the server before doors: it had
//! no `UseDoor`, and a shut doorway was a wall for good.

use crate::common::*;
use projectdawn_server::world::doors::{DOOR_CLOSE_SECS, DOOR_REACH};
use projectdawn_server::world::obstacles::{Obstacles, Prism, BODY_RADIUS};

const Z: f32 = 100.0;
/// The door's two faces, and its middle.
const OUTER: f32 = 10.0;
const INNER: f32 = 10.3;
const MIDDLE: f32 = 10.15;

const EAST: Vec3 = Vec3 {
    x: 1.0,
    y: 0.0,
    z: 0.0,
};
const WEST: Vec3 = Vec3 {
    x: -1.0,
    y: 0.0,
    z: 0.0,
};

fn house() -> Obstacles {
    Obstacles::from_prisms(&[
        Prism::rect(OUTER, Z - 5.0, INNER, Z - 0.55, 0.0, 3.0),
        Prism::rect(OUTER, Z + 0.55, INNER, Z + 5.0, 0.0, 3.0),
        Prism::rect(OUTER, Z - 5.3, 20.0, Z - 5.0, 0.0, 3.0),
        Prism::rect(OUTER, Z + 5.0, 20.0, Z + 5.3, 0.0, 3.0),
        Prism::rect(19.7, Z - 5.0, 20.0, Z + 5.0, 0.0, 3.0),
        Prism::door(OUTER, Z - 0.55, INNER, Z + 0.55, 0.0, 2.3),
    ])
    .expect("valid test obstacles")
}

fn at(x: f32, z: f32) -> Vec3 {
    Vec3 { x, y: 0.0, z }
}

/// What the server told this client about doors, and the lines it said, in `d`.
async fn heard(c: &mut WorldClient, d: Duration) -> (Vec<(u16, bool)>, Vec<String>) {
    let msgs = c.collect_for(d).await;
    let doors = msgs
        .iter()
        .filter_map(|m| match m {
            ServerWorldMsg::DoorState { door, open } => Some((*door, *open)),
            _ => None,
        })
        .collect();
    (doors, system_lines(&msgs))
}

async fn wait_door(c: &mut WorldClient, open: bool, within: Duration) -> bool {
    c.wait_for(
        CHANNEL_SYSTEM,
        within,
        |m| matches!(m, ServerWorldMsg::DoorState { door: 0, open: o } if *o == open),
    )
    .await
    .is_some()
}

/// Shut, the door holds a body that walks at it as any wall does; opened, it is
/// walked through; ten seconds later it shuts by itself and holds the same body
/// in. Everyone in the world is told each time, and one who enters while it
/// stands open is told that it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_door_holds_a_body_until_it_is_opened_and_shuts_by_itself() {
    let h = start_with_obstacles(house()).await;
    let (mut a, a_id) = player_at(&h, "doorman", 6.0, Z).await;
    let (mut b, _b_id) = player_at(&h, "doorwatch", 2.0, Z + 10.0).await;
    let mut seq: u32 = 1;

    hold_direction(&mut a, &mut seq, a_id, EAST, 40).await;
    let rest = own_position_now(&mut a, a_id).await;
    assert!(
        (rest.x - (OUTER - BODY_RADIUS)).abs() < 0.02,
        "a shut door is a wall: {rest:?}"
    );

    b.pump_for(Duration::from_millis(100)).await;
    a.send_use_door(0, true);
    let opened = Instant::now();
    assert!(wait_door(&mut a, true, Duration::from_secs(2)).await);
    assert!(
        wait_door(&mut b, true, Duration::from_secs(2)).await,
        "everyone in the world is told"
    );
    hold_direction(&mut a, &mut seq, a_id, EAST, 30).await;
    let inside = own_position_now(&mut a, a_id).await;
    assert!(
        inside.x > INNER + 2.0,
        "open, it is walked through: {inside:?}"
    );

    // One who enters now is told it stands open, before anything else is
    // asked of them.
    let (session, c_id, _stale) =
        provision_client(&h.auth_url, "latecomer", "latecomera", "Human", "Warrior").await;
    seed_position(&h.db_url, c_id, 2.0, Z - 10.0).await;
    let token = request_world_token(&h.auth_url, &session, c_id).await;
    let mut c = WorldClient::start(token, &session, c_id).await;
    let told = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::DoorStates { .. })
        })
        .await;
    assert!(
        matches!(&told, Some(ServerWorldMsg::DoorStates { open }) if open == &[0]),
        "the latecomer is told: {told:?}"
    );

    assert!(
        wait_door(&mut a, false, Duration::from_secs(12)).await,
        "it shuts by itself"
    );
    let stood = opened.elapsed().as_secs_f32();
    assert!(
        (DOOR_CLOSE_SECS - 0.5..DOOR_CLOSE_SECS + 1.5).contains(&stood),
        "after {stood} s"
    );
    let from = own_position_now(&mut a, a_id).await;
    assert!(from.x > INNER + BODY_RADIUS, "still inside: {from:?}");
    hold_direction(&mut a, &mut seq, a_id, WEST, 60).await;
    let held = own_position_now(&mut a, a_id).await;
    assert!(
        (held.x - (INNER + BODY_RADIUS)).abs() < 0.02,
        "shut again, it holds from the inside too: {held:?}"
    );
}

/// Ledger, rows 2 and 8: out of reach, dead, or naming a door that is not
/// there, nothing happens to the door; and a flood of messages moves it once
/// in a quarter of a second at the most.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_door_is_worked_from_within_reach_by_the_living_and_not_by_a_flood() {
    let h = start_with_obstacles(house()).await;
    let (mut a, a_id) = gm_at(&h, "farhand", "Warrior", 1, MIDDLE - DOOR_REACH - 1.0, Z).await;
    let mut seq: u32 = 1;

    a.send_use_door(0, true);
    let (doors, lines) = heard(&mut a, Duration::from_millis(600)).await;
    assert!(doors.is_empty(), "opened from out of reach: {doors:?}");
    assert_eq!(lines, vec!["That door is too far away."]);
    a.send_use_door(7, true);
    let (doors, lines) = heard(&mut a, Duration::from_millis(600)).await;
    assert!(doors.is_empty() && lines.is_empty(), "{doors:?} {lines:?}");

    // Two metres nearer, a hundred messages in one breath, each the opposite
    // of the one before.
    let here = own_position_now(&mut a, a_id).await;
    walk_until_within(&mut a, &mut seq, a_id, here, at(OUTER - 1.5, Z), 0.3).await;
    for k in 0..100 {
        a.send_use_door(0, k % 2 == 0);
    }
    let (doors, _) = heard(&mut a, Duration::from_millis(900)).await;
    assert_eq!(doors, vec![(0, true)], "one of a hundred was taken");

    // The dead work nothing: shut or open, it stays as it is.
    a.send_damage_self(1_000_000);
    a.pump_for(Duration::from_millis(400)).await;
    a.send_use_door(0, false);
    let (doors, lines) = heard(&mut a, Duration::from_millis(600)).await;
    assert!(doors.is_empty(), "a corpse shut the door: {doors:?}");
    assert!(
        lines.iter().any(|l| l == "You cannot do that while dead."),
        "{lines:?}"
    );
}

/// Ledger, row 3: a door never shuts on a body. With one standing in the
/// doorway a hand on the door is refused, the ten seconds run out and it stays
/// open; the moment the doorway is clear it shuts, and the body that stood
/// there is where it walked to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_door_waits_for_whoever_stands_in_the_doorway() {
    let h = start_with_obstacles(house()).await;
    let (mut a, a_id) = player_at(&h, "threshold", OUTER - 1.5, Z).await;
    let (mut b, _b_id) = player_at(&h, "slammer", OUTER - 1.5, Z + 1.5).await;
    let mut seq: u32 = 1;

    a.send_use_door(0, true);
    let opened = Instant::now();
    assert!(wait_door(&mut a, true, Duration::from_secs(2)).await);
    let start = own_position_now(&mut a, a_id).await;
    walk_until_within(&mut a, &mut seq, a_id, start, at(MIDDLE, Z), 0.15).await;
    // Read again at rest: the last step was still on its way.
    let stood = own_position_now(&mut a, a_id).await;
    assert!((stood.x - MIDDLE).abs() < 0.4, "in the doorway: {stood:?}");

    // The other one has heard it open; what it hears from here on is its own.
    let (doors, _) = heard(&mut b, Duration::from_millis(200)).await;
    assert_eq!(doors, vec![(0, true)]);
    b.send_use_door(0, false);
    let (doors, lines) = heard(&mut b, Duration::from_millis(600)).await;
    assert!(doors.is_empty(), "shut on a body: {doors:?}");
    assert_eq!(lines, vec!["Someone is in the doorway."]);

    // Its ten seconds run out, and two more, and it stands open.
    let left = Duration::from_secs_f32(DOOR_CLOSE_SECS + 2.0).saturating_sub(opened.elapsed());
    // (`heard` beats for both: ten seconds without a word is a dropped link,
    // and a bare `pump_for` says nothing.)
    let ((doors, _), (told, _)) = tokio::join!(heard(&mut a, left), heard(&mut b, left));
    assert!(doors.is_empty(), "shut by itself on a body: {doors:?}");
    assert!(told.is_empty(), "or told the other one so: {told:?}");
    let still = own_position_now(&mut a, a_id).await;
    assert!(
        (still.x - stood.x).abs() < 0.02 && (still.z - stood.z).abs() < 0.02,
        "nothing moved it: {still:?}"
    );

    // It walks on, east and nowhere else: a door that shut on it would have
    // put it back, or aside.
    let seen = hold_direction(&mut a, &mut seq, a_id, EAST, 10).await;
    assert!(
        seen.windows(2).all(|w| w[1].x >= w[0].x - 0.01)
            && seen.iter().all(|p| (p.z - Z).abs() < 0.02),
        "it was moved: {seen:?}"
    );
    let (doors, _) = heard(&mut b, Duration::from_millis(1_500)).await;
    assert_eq!(doors, vec![(0, false)], "clear, it shuts");
    let rest = own_position_now(&mut a, a_id).await;
    assert!(
        rest.x > INNER + BODY_RADIUS - 0.01,
        "on the side it walked to"
    );
}

/// Ledger, row 4: a shut door blocks a spell, an open one lets it through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spell_stops_at_a_shut_door_and_passes_an_open_one() {
    let h = start_with_obstacles(house()).await;
    let (mut a, a_id) = gm_at(&h, "doorcaster", "Cleric", 5, OUTER - 2.5, Z).await;
    // Inside, looking west: the dummy stands three metres before it.
    let (mut b, _b_id) = gm_at(&h, "doorbait", "Warrior", 5, 18.0, Z).await;
    b.send_move_facing(1, at(0.0, 0.0), std::f32::consts::FRAC_PI_2);
    b.pump_for(Duration::from_millis(200)).await;
    let (dummy, stands) = spawn_dummy(&mut b, "Door Dummy", 0, 0.0).await;
    assert!(
        (stands.x - 15.0).abs() < 0.1 && (stands.z - Z).abs() < 0.1,
        "the dummy stands behind the door: {stands:?}"
    );
    a.pump_for(Duration::from_millis(300)).await;

    a.send_cast_spell("Smite", Some(dummy));
    assert!(
        a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::CastFail { caster, reason }
                if *caster == a_id as u64 && reason == "You cannot see your target.")
        })
        .await
        .is_some(),
        "a Smite at a shut door is refused as unseen"
    );
    a.send_use_door(0, true);
    assert!(wait_door(&mut a, true, Duration::from_secs(2)).await);
    a.send_cast_spell("Smite", Some(dummy));
    assert!(
        a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::Hit { attacker, target, .. }
                if *attacker == a_id as u64 && *target == dummy)
        })
        .await
        .is_some(),
        "through the open door the Smite lands"
    );
}

/// The user's rule of 2026-12-22, in the world: a gnoll that has seen someone
/// slip inside and shut the door behind them opens it and comes in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gnoll_opens_the_door_that_was_shut_on_it() {
    let h = start_with_obstacles(house()).await;
    let (mut a, a_id) = gm_at(&h, "slippedin", "Warrior", 20, OUTER - 1.0, Z).await;
    let mut seq: u32 = 1;
    // Looking east; the gnoll is to come from the west, so it is spawned
    // behind, slow enough to be shut out.
    a.send_move_facing(seq, at(0.0, 0.0), std::f32::consts::FRAC_PI_2);
    seq += 1;
    a.pump_for(Duration::from_millis(200)).await;
    a.send_dev_spawn("Gnoll Raider", 1, 100_000.0, 0, 1.6, 30.0);
    let gnoll = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == "Gnoll Raider")
        })
        .await;
    let Some(ServerWorldMsg::EnemySpawn { id: gnoll, pos, .. }) = gnoll else {
        panic!("the gnoll spawns");
    };
    assert!(pos.x < OUTER - 3.0, "outside, west of the door: {pos:?}");

    a.send_use_door(0, true);
    assert!(wait_door(&mut a, true, Duration::from_secs(2)).await);
    let here = own_position_now(&mut a, a_id).await;
    walk_until_within(&mut a, &mut seq, a_id, here, at(INNER + 1.2, Z), 0.3).await;
    a.pump_for(Duration::from_millis(300)).await;
    a.send_use_door(0, false);
    let shut = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(4), |m| {
            matches!(
                m,
                ServerWorldMsg::DoorState {
                    door: 0,
                    open: false
                }
            )
        })
        .await;
    if shut.is_none() {
        // The gnoll was already on the threshold; asked again once it is in
        // would prove nothing, so say so.
        panic!("the door was not shut before the gnoll reached it");
    }
    let here = own_position_now(&mut a, a_id).await;
    walk_until_within(&mut a, &mut seq, a_id, here, at(17.0, Z), 0.4).await;
    assert!(
        wait_door(&mut a, true, Duration::from_secs(8)).await,
        "the gnoll opens it"
    );
    let came = a
        .wait_for(
            CHANNEL_POSITION,
            Duration::from_secs(8),
            |m| matches!(m, ServerWorldMsg::Position { id, pos, .. } if *id == gnoll && pos.x > INNER + 1.0),
        )
        .await;
    assert!(came.is_some(), "and comes in");
}

/// Ledger, row 7: a character saved in a small room behind a shut door enters
/// the world there, not out in the street because the door happens to be shut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_login_in_a_shut_room_stays_in_the_room() {
    let closet = Obstacles::from_prisms(&[
        Prism::rect(OUTER, Z - 1.2, INNER, Z - 0.55, 0.0, 3.0),
        Prism::rect(OUTER, Z + 0.55, INNER, Z + 1.2, 0.0, 3.0),
        Prism::rect(OUTER, Z - 1.5, 13.0, Z - 1.2, 0.0, 3.0),
        Prism::rect(OUTER, Z + 1.2, 13.0, Z + 1.5, 0.0, 3.0),
        Prism::rect(12.7, Z - 1.2, 13.0, Z + 1.2, 0.0, 3.0),
        Prism::door(OUTER, Z - 0.55, INNER, Z + 0.55, 0.0, 2.3),
    ])
    .expect("valid test obstacles");
    let h = start_with_obstacles(closet).await;
    let (mut a, a_id) = player_at(&h, "closeted", 11.9, Z + 0.4).await;
    let stood = own_position_now(&mut a, a_id).await;
    assert!(
        (stood.x - 11.9).abs() < 0.02 && (stood.z - (Z + 0.4)).abs() < 0.02,
        "moved out of its room: {stood:?}"
    );
}

/// A door never shuts on a vehicle, and nobody works one from aboard (vehicles,
/// the client repo's docs/design/vehicles.md). A gate four metres wide in a
/// wall along x = 10, with no lintel. Its owner stands 0.6 m short of it, out
/// of the gateway, and puts a gyrocopter down there: its hull reaches into the
/// open gateway and nobody's body does. The gate stands open past its ten
/// seconds and is not shut by hand: shut, its leaf would be a solid inside the
/// hull, and the gyrocopter could not move again until somebody opened it.
/// From the seat the gate is not worked at all. The gyrocopter put away, the
/// gate shuts by itself. On the server before this the gate shut on the hull at
/// its ten seconds, and the rider was told they were flying.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_door_does_not_shut_on_a_vehicle_and_is_not_worked_from_one() {
    use crate::vehicles::{says, until_says, vehicle_spawns};
    const GYRO_KEY: &str = "res://data/loot/items/gyrocopter_key.tres";
    const PUT_AWAY: &str = "You put your Gnomish Gyrocopter away.";
    let gate = Obstacles::from_prisms(&[
        Prism::rect(OUTER, Z - 8.0, INNER, Z - 2.0, 0.0, 5.0),
        Prism::rect(OUTER, Z + 2.0, INNER, Z + 8.0, 0.0, 5.0),
        Prism::door(OUTER, Z - 2.0, INNER, Z + 2.0, 0.0, 5.0),
    ])
    .expect("valid test obstacles");
    let h = start_with_obstacles(gate).await;
    let (session, a_id, _stale) =
        provision_client(&h.auth_url, "gatekeeper", "gatekeepera", "Human", "Warrior").await;
    seed_position(&h.db_url, a_id, OUTER - 0.6, Z).await;
    give_char_item(&h.db_url, a_id, "base", 0, GYRO_KEY, 1).await;
    let token = request_world_token(&h.auth_url, &session, a_id).await;
    let mut a = WorldClient::start(token, &session, a_id).await;
    a.pump_for(Duration::from_millis(300)).await;
    let (mut b, _b_id) = player_at(&h, "gatewatch", OUTER - 2.0, Z + 1.5).await;

    // The gate opened, and the gyrocopter under its owner beside it.
    a.send_use_door(0, true);
    assert!(wait_door(&mut a, true, Duration::from_secs(2)).await);
    a.send_use_consumable_base(0);
    let (msgs, _) = tokio::join!(
        until_says(&mut a, "You take the helm of your Gnomish Gyrocopter"),
        heard(&mut b, Duration::from_millis(500)),
    );
    assert_eq!(
        vehicle_spawns(&msgs).len(),
        1,
        "the gyrocopter is put down: {msgs:?}"
    );

    // From the seat a door is not worked, and the rider is told why in a
    // rider's words.
    a.send_use_door(0, false);
    let ((doors, lines), _) = tokio::join!(
        heard(&mut a, Duration::from_millis(600)),
        heard(&mut b, Duration::from_millis(600)),
    );
    assert!(
        doors.is_empty()
            && lines
                .iter()
                .any(|l| l == "You cannot do that while aboard."),
        "worked from a seat: {doors:?} {lines:?}"
    );

    // Past its ten seconds the gate stands open: nobody's body is in the
    // gateway, the hull is.
    let long = Duration::from_secs_f32(DOOR_CLOSE_SECS + 2.0);
    let ((a_doors, _), (b_doors, _)) = tokio::join!(heard(&mut a, long), heard(&mut b, long));
    assert!(
        a_doors.is_empty() && b_doors.is_empty(),
        "the gate shut on the hull: {a_doors:?} {b_doors:?}"
    );
    // Nor is it shut by hand, from the ground beside it.
    b.send_use_door(0, false);
    let ((doors, lines), _) = tokio::join!(
        heard(&mut b, Duration::from_millis(600)),
        heard(&mut a, Duration::from_millis(600)),
    );
    assert!(
        doors.is_empty() && lines.iter().any(|l| l == "Something is in the doorway."),
        "shut by hand on the hull: {doors:?} {lines:?}"
    );

    // The gyrocopter put away, the gate shuts by itself.
    a.send_use_consumable_base(0);
    let (msgs, (b_doors, _)) = tokio::join!(
        until_says(&mut a, PUT_AWAY),
        heard(&mut b, Duration::from_secs(3)),
    );
    assert!(says(&msgs, PUT_AWAY), "{msgs:?}");
    assert!(
        b_doors.contains(&(0, false)),
        "with the hull gone the gate shuts: {b_doors:?}"
    );
}

/// What is asked in the very tick of boarding is not carried out from the
/// seat. A `Board`, a `UseDoor` and a `LootAll` that reach the server together
/// are all read with the body still on foot, so the gate that refuses a rider
/// lets all three by; the body is then seated, and the door and the loot were
/// worked from where the vehicle had put it. The steps that act ask again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_asked_in_the_tick_of_boarding_is_not_done_from_the_seat() {
    use crate::vehicles::{says, until_says, vehicle_spawns};
    const GYRO_KEY: &str = "res://data/loot/items/gyrocopter_key.tres";
    const BREAD: &str = "res://data/loot/items/bread_loaf.tres";
    const ABOARD: &str = "You cannot do that while aboard.";
    let gate = Obstacles::from_prisms(&[
        Prism::rect(OUTER, Z - 8.0, INNER, Z - 2.0, 0.0, 5.0),
        Prism::rect(OUTER, Z + 2.0, INNER, Z + 8.0, 0.0, 5.0),
        Prism::door(OUTER, Z - 2.0, INNER, Z + 2.0, 0.0, 5.0),
    ])
    .expect("valid test obstacles");
    let h = start_with_obstacles(gate).await;
    let (session, a_id, _stale) =
        provision_client(&h.auth_url, "boarder", "boardera", "Human", "Warrior").await;
    // (Far enough from the shut gate for the hull to lie beside it, near
    // enough for a hand to reach it from the ground and from the seat.)
    seed_position(&h.db_url, a_id, OUTER - 2.6, Z).await;
    give_char_item(&h.db_url, a_id, "base", 0, GYRO_KEY, 1).await;
    give_char_item(&h.db_url, a_id, "base", 1, BREAD, 1).await;
    let token = request_world_token(&h.auth_url, &session, a_id).await;
    let mut a = WorldClient::start(token, &session, a_id).await;
    a.pump_for(Duration::from_millis(300)).await;

    // A loaf dropped at the owner's feet, the gyrocopter put down beside the
    // shut gate, and its owner on foot again beside both.
    a.send_drop_item("base", 1, 1);
    let bag = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::LootBagSpawn { .. })
        })
        .await
        .and_then(|m| match m {
            ServerWorldMsg::LootBagSpawn { bag_id, .. } => Some(bag_id),
            _ => None,
        })
        .expect("the loaf lies on the ground");
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You take the helm of your Gnomish Gyrocopter").await;
    let spawns = vehicle_spawns(&msgs);
    assert_eq!(spawns.len(), 1, "the gyrocopter is put down: {msgs:?}");
    let vehicle = spawns[0].0;
    // (A body waits a moment between two places, each way.)
    a.pump_for(Duration::from_millis(2500)).await;
    a.send_disembark();
    let msgs = until_says(&mut a, "You step down.").await;
    assert!(says(&msgs, "You step down."), "{msgs:?}");
    a.pump_for(Duration::from_millis(2500)).await;

    // All three in one batch: aboard, and neither the gate nor the loaf moved.
    a.send_board(vehicle, protocol::world::ANY_SEAT);
    a.send_use_door(0, true);
    a.send_loot_all(bag);
    let msgs = a.collect_for(Duration::from_millis(900)).await;
    let lines = system_lines(&msgs);
    assert!(
        lines.iter().any(|l| l.starts_with("You take the helm")),
        "the boarding itself went through: {lines:?}"
    );
    assert!(
        !msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::DoorState { .. })),
        "the gate was worked from the seat: {msgs:?}"
    );
    assert!(
        !msgs.iter().any(|m| matches!(
            m,
            ServerWorldMsg::LootGranted { .. } | ServerWorldMsg::InventoryDelta { .. }
        )) && !crate::vehicles::despawned(&msgs, bag),
        "the loaf was taken from the seat: {msgs:?}"
    );
    assert_eq!(
        lines.iter().filter(|l| *l == ABOARD).count(),
        2,
        "each was refused in a rider's words: {lines:?}"
    );
}
