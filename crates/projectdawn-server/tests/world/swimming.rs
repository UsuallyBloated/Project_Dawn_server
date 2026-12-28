//! Swimming (the client repo's docs/design/water_and_swimming.md, slice 1): the server
//! carries a body in swimming-depth water between the bed and the floating height. The
//! test boots a server with a lake of its own (`start_with_terrain`) on the row z = 100,
//! north of every camp: a trench along z in a 40 m plate of 2 m cells centred on x = -140,
//! dry ground at 10 m either side, banks, and a bed at 4 m under water whose level is 9 m
//! (so a floating body rides at 7.7 m).
//!
//! It fails on the server before swimming, which walked the body down the bank and along
//! the bed at its run speed, 5 m under the surface.
//!
//! Rivers (docs/design/rivers_and_currents.md): a swimmer that strokes nothing is
//! carried down a river by its current, and one with no skill swims up it. It fails on
//! the server before rivers, which left an idle swimmer where it was.
//!
//! Slice 2 (air): a diver's air runs down, the drowning doubles and kills, the corpse of
//! a body that died afloat lies on the bed, and a body that leaves under water comes back
//! at its depth with the air it left with. Each fails on the server before air, which
//! sent no `BreathUpdate` and let a body stand on a lake bed for ever.

use crate::common::*;
use projectdawn_server::world::terrain::Terrain;
use projectdawn_server::world::water::{
    River, RiverPoint, Water, Waters, AIR_SECS_UNSKILLED, DROWN_FIRST_DAMAGE, FLOAT_DRAFT,
};
use std::sync::Arc;

const Z: f32 = 100.0;
const MID_X: f32 = -140.0;
const LEVEL: f32 = 9.0;
const BED: f32 = 4.0;

fn lake() -> Terrain {
    #[rustfmt::skip]
    let profile = [
        10.0, 10.0, 10.0, 10.0, 9.5, 8.5, 7.0, 5.0,
        BED, BED, BED, BED, BED,
        5.0, 7.0, 8.5, 9.5, 10.0, 10.0, 10.0, 10.0,
    ];
    let mut heights = Vec::with_capacity(21 * 21);
    for _ in 0..21 {
        heights.extend_from_slice(&profile);
    }
    let waters = Waters::new(vec![Water {
        name: "the test lake".into(),
        center: [MID_X, Z],
        level: LEVEL,
        radius: 12.0,
    }])
    .expect("a valid lake");
    Terrain::from_heights(20, 2.0, [MID_X, 0.0, Z], 0.0, heights)
        .expect("a valid plate")
        .with_waters(Arc::new(waters))
}

/// Send Moves along `dir`, one a tick, reading the Position fan as they go.
async fn steer(c: &mut WorldClient, seq: &mut u32, dir: Vec3, ticks: u32) {
    for _ in 0..ticks {
        c.send_move(*seq, dir);
        *seq += 1;
        tick_one(&mut c.client, &mut c.transport);
        c.drain_positions();
        next_tick().await;
    }
}

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

/// A walker goes down the bank into the lake and is afloat at the floating height over
/// the middle, not on the bed; a vertical it sends dives it to the bed and no further.
/// Down on the bed it sits, as Monsters and Memories allows (the user, 2026-12-17: a
/// caster meditates under water with Enduring Breath): the seated body holds its depth
/// and a /camp, which needs the server's seated flag, is accepted. On dry ground the
/// same vertical moved nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walker_swims_the_lake_and_dives_to_its_bed() {
    let h = start_with_terrain(lake()).await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "swimmer", "Swimma", "Human", "Warrior").await;
    seed_position(&h.db_url, char_id, MID_X - 18.0, Z).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;
    let mut seq: u32 = 1;

    let dry = own_position_now(&mut c, char_id).await;
    assert!(
        (dry.y - 10.0).abs() < 0.05,
        "entering on dry ground: {dry:?}"
    );
    // A vertical on dry ground is nobody's: only the water and a GM's flight read one.
    steer(&mut c, &mut seq, v(0.0, 1.0, 0.0), 20).await;
    let still = own_position_now(&mut c, char_id).await;
    assert!(
        (still.y - 10.0).abs() < 0.05 && (still.x - dry.x).abs() < 0.05,
        "a vertical on dry ground moves nobody: {still:?}"
    );

    // East, down the bank and out over the bed, on the server's word.
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut at = still;
    while at.x < MID_X - 1.0 {
        assert!(
            Instant::now() < deadline,
            "never reached the middle of the lake: {at:?}"
        );
        steer(&mut c, &mut seq, v(1.0, 0.0, 0.0), 10).await;
        at = own_position_now(&mut c, char_id).await;
    }
    assert!(
        (at.y - (LEVEL - FLOAT_DRAFT)).abs() < 0.02,
        "afloat at the floating height over a bed 3.7 m below: {at:?}"
    );

    // Down: to the bed and no further.
    steer(&mut c, &mut seq, v(0.0, -1.0, 0.0), 60).await;
    let dived = own_position_now(&mut c, char_id).await;
    assert!(
        (dived.y - BED).abs() < 0.02,
        "dived to the bed, not under it: {dived:?}"
    );
    // Up: to the floating height and no further.
    steer(&mut c, &mut seq, v(0.0, 1.0, 0.0), 80).await;
    let risen = own_position_now(&mut c, char_id).await;
    assert!(
        (risen.y - (LEVEL - FLOAT_DRAFT)).abs() < 0.02,
        "risen to the floating height, not above it: {risen:?}"
    );

    // Back down to the bed, and it sits there: no refusal, it stays at its depth,
    // and the camp that needs the seated flag is accepted.
    steer(&mut c, &mut seq, v(0.0, -1.0, 0.0), 60).await;
    // The last stroke stands a body for as long as it is the latest Move (half a
    // second), as a held key would; then it sits.
    c.pump_for(Duration::from_millis(700)).await;
    c.send_sit();
    let refused = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(1), |m| {
            matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text == "You cannot sit while swimming.")
        })
        .await;
    assert!(refused.is_none(), "a sit in the water is not refused");
    let seated = own_position_now(&mut c, char_id).await;
    assert!(
        (seated.y - BED).abs() < 0.02,
        "seated on the bed, it holds its depth: {seated:?}"
    );
    c.send_camp();
    let camp = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::CampUpdate { active: true, .. })
        })
        .await;
    assert!(camp.is_some(), "seated under water, /camp is accepted");
}

// --- Air (slice 2) ---------------------------------------------------------------------

/// A character put in the middle of the lake before it enters the world: it comes in on
/// the bed, 3.7 m under the floating height, with its head under.
async fn diver(h: &Harness, name: &str, gm: bool) -> (WorldClient, i64, String) {
    let user = format!("u{name}");
    let (session, char_id, stale) =
        provision_client(&h.auth_url, &user, name, "Human", "Warrior").await;
    seed_position(&h.db_url, char_id, MID_X, Z).await;
    let token = if gm {
        gm_world_token(&h.auth_url, &h.db_url, &user, &session, char_id).await
    } else {
        drop(stale);
        request_world_token(&h.auth_url, &session, char_id).await
    };
    (
        WorldClient::start(token, &session, char_id).await,
        char_id,
        session,
    )
}

/// The same diver put `y` high in the water before it enters the world.
async fn diver_at(h: &Harness, name: &str, y: f32) -> (WorldClient, i64, String) {
    let user = format!("u{name}");
    let (session, char_id, stale) =
        provision_client(&h.auth_url, &user, name, "Human", "Warrior").await;
    seed_position(&h.db_url, char_id, MID_X, Z).await;
    seed_height(&h.db_url, char_id, y).await;
    drop(stale);
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    (
        WorldClient::start(token, &session, char_id).await,
        char_id,
        session,
    )
}

/// The next system message that matches, kept alive with heartbeats over a wait longer
/// than the server's heartbeat timeout.
async fn wait_alive(
    c: &mut WorldClient,
    total: Duration,
    pred: impl Fn(&ServerWorldMsg) -> bool,
) -> Option<ServerWorldMsg> {
    let end = Instant::now() + total;
    while Instant::now() < end {
        c.send_heartbeat();
        if let Some(m) = c
            .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), &pred)
            .await
        {
            return Some(m);
        }
    }
    None
}

fn air_of(m: &ServerWorldMsg) -> Option<(f32, f32)> {
    match m {
        ServerWorldMsg::BreathUpdate {
            air_secs,
            full_secs,
            ..
        } => Some((*air_secs, *full_secs)),
        _ => None,
    }
}

fn drowning_line(m: &ServerWorldMsg, damage: f32) -> bool {
    matches!(m, ServerWorldMsg::ChatMessage { text, .. }
        if *text == format!("You are drowning! You take {} damage.", damage as i64))
}

/// A body on the bed is told its air as it runs down a second a second; thirty seconds
/// in it is out, two seconds later the drowning costs 10, two more and it costs 20, which
/// a level 1 Warrior's 28 hit points do not survive: it dies by the death sweep like any
/// other, and its corpse lies on the bed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_diver_runs_out_of_air_and_drowns() {
    let h = start_with_terrain(lake()).await;
    let (mut c, char_id, _session) = diver(&h, "Drowna", false).await;

    let first = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            air_of(m).is_some()
        })
        .await
        .and_then(|m| air_of(&m))
        .expect("the air is told on entering the world");
    assert_eq!(first.1, AIR_SECS_UNSKILLED, "thirty seconds with no skill");
    assert!(
        first.0 > AIR_SECS_UNSKILLED - 1.0,
        "and nearly all of it: {first:?}"
    );
    let began = Instant::now();

    // Ten seconds of it gone no sooner than ten seconds later: a second a
    // second, never faster. (The server counts its own ticks, so a loaded
    // machine only makes the air last longer by the clock: the bounds here
    // are the least times, and the waits are generous.)
    let later = wait_alive(&mut c, Duration::from_secs(40), |m| {
        air_of(m).is_some_and(|(air, _)| air <= 20.0)
    })
    .await
    .and_then(|m| air_of(&m))
    .expect("the air runs down");
    let took = began.elapsed().as_secs_f32();
    assert!(
        took >= 8.5 && later.0 > 18.5,
        "ten seconds of air took {took} s: {later:?}"
    );

    // Out of air, then the drowning: 10, then 20.
    assert!(
        wait_alive(&mut c, Duration::from_secs(70), |m| drowning_line(
            m,
            DROWN_FIRST_DAMAGE
        ))
        .await
        .is_some(),
        "the first drowning hit and its line"
    );
    let since = began.elapsed().as_secs_f32();
    assert!(
        since >= 30.5,
        "the first hit comes no sooner than two seconds after thirty seconds of air: {since} s"
    );
    let first_hit = Instant::now();
    // The water struck no blow: hurt by it a moment ago, the diver is in no fight, and a
    // Board is answered about the vehicle it names (here a made-up one). Drowning counted
    // as a fight for ten seconds, so a swimmer out of air was refused the boat beside
    // them and drowned there.
    const NOTHING: &str = "There is nothing in reach to board.";
    const IN_A_FIGHT: &str = "You cannot board in the middle of a fight.";
    c.send_board(
        protocol::world::VEHICLE_ID_BASE + 987_654,
        protocol::world::ANY_SEAT,
    );
    let answer = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(1), |m| {
            matches!(m, ServerWorldMsg::ChatMessage { text, .. }
                if text == NOTHING || text == IN_A_FIGHT)
        })
        .await;
    assert!(
        matches!(&answer, Some(ServerWorldMsg::ChatMessage { text, .. }) if text == NOTHING),
        "drowning is no fight: {answer:?}"
    );
    assert!(
        wait_alive(&mut c, Duration::from_secs(12), |m| drowning_line(
            m,
            DROWN_FIRST_DAMAGE * 2.0
        ))
        .await
        .is_some(),
        "the second hit is double the first"
    );
    assert!(
        first_hit.elapsed().as_secs_f32() >= 1.5,
        "and comes two seconds after it, not at once"
    );
    // 30 of 28 hit points: dead, the corpse on the bed.
    let corpse = wait_alive(&mut c, Duration::from_secs(10), |m| {
        matches!(m, ServerWorldMsg::CorpseSpawn { owner_id, .. } if *owner_id == char_id as u64)
    })
    .await
    .expect("the drowned body dies by the death sweep and leaves a corpse");
    if let ServerWorldMsg::CorpseSpawn { pos, .. } = corpse {
        assert!((pos.y - BED).abs() < 0.05, "the corpse on the bed: {pos:?}");
    }
}

/// A body that dies afloat leaves its corpse on the bed under it, not at the surface: the
/// owner dives for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_that_dies_afloat_leaves_its_corpse_on_the_bed() {
    let h = start_with_terrain(lake()).await;
    let (mut c, char_id, _session) = diver(&h, "Floata", true).await;
    let mut seq: u32 = 1;
    steer(&mut c, &mut seq, v(0.0, 1.0, 0.0), 80).await;
    let afloat = own_position_now(&mut c, char_id).await;
    assert!(
        (afloat.y - (LEVEL - FLOAT_DRAFT)).abs() < 0.02,
        "risen to the floating height: {afloat:?}"
    );
    c.send_damage_self(100_000);
    let corpse = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
            matches!(m, ServerWorldMsg::CorpseSpawn { owner_id, .. } if *owner_id == char_id as u64)
        })
        .await
        .expect("the body dies and leaves a corpse");
    if let ServerWorldMsg::CorpseSpawn { pos, .. } = corpse {
        assert!(
            (pos.y - BED).abs() < 0.05 && (pos.x - afloat.x).abs() < 0.5,
            "the corpse lies on the bed under where the body floated: {pos:?}"
        );
    }
}

/// Leaving is no way to a fresh breath, nor to the surface: a body that leaves the world
/// under water comes back where it was, at its depth, with the air it left with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_that_leaves_under_water_comes_back_as_it_left() {
    let h = start_with_terrain(lake()).await;
    // Put a metre and a half up from the bed before it enters the world, neither on the
    // bed nor at the surface: a login over water holds the saved height between the two.
    // (It swam up there, by so many strokes, then by a few at a time by where it was.
    // A stroke goes on for as long as it is the latest Move, and on a busy machine the
    // moves come slower than the server's ticks: either way it was carried out over the
    // top now and then, and the test failed by the clock. Nothing here goes by it now.)
    let (mut c, char_id, session) = diver_at(&h, "Leava", BED + 1.5).await;
    let depth = own_position_now(&mut c, char_id).await;
    assert!(
        depth.y > BED + 1.0 && depth.y < LEVEL - FLOAT_DRAFT - 1.0,
        "part of the way up: {depth:?}"
    );
    let left_with = wait_alive(&mut c, Duration::from_secs(12), |m| {
        air_of(m).is_some_and(|(air, _)| air <= 24.0)
    })
    .await
    .and_then(|m| air_of(&m))
    .expect("the air runs down");
    c.send_disconnect();
    c.pump_for(Duration::from_millis(300)).await;
    drop(c);

    // By way of the lobby once, and out of it again. (The login takes what
    // the diver owes out of the ledger, and a quit from there forgot it: a
    // fresh breath for the price of a login; the review of 2026-12-23.)
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut lobby = WorldClient::start_in_the_lobby(token, &session, char_id).await;
    lobby.send_disconnect();
    lobby.pump_for(Duration::from_millis(300)).await;
    drop(lobby);

    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut back = WorldClient::start(token, &session, char_id).await;
    let air = back
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            air_of(m).is_some()
        })
        .await
        .and_then(|m| air_of(&m))
        .expect("the air is told on entering the world");
    assert!(
        air.0 <= left_with.0 + 0.1 && air.0 > left_with.0 - 3.0,
        "back with the air it left with ({left_with:?}), not a fresh thirty seconds: {air:?}"
    );
    let at = own_position_now(&mut back, char_id).await;
    assert!(
        (at.y - depth.y).abs() < 0.3,
        "back at its depth ({depth:?}), not on the bed and not at the surface: {at:?}"
    );
}

// --- The pose relay -------------------------------------------------------------------

/// A watcher on the bank is told Swimming when a walker goes out into the lake, and
/// Standing when it climbs out again (the pose relay, the client repo's
/// docs/design/pose_relay.md). Fails on the server before the relay, which told nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watcher_on_the_bank_is_told_a_swimmer_swims() {
    let h = start_with_terrain(lake()).await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "poseswim", "Paddla", "Human", "Warrior").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "posebank", "Banka", "Human", "Warrior").await;
    seed_position(&h.db_url, a_char_id, MID_X - 16.0, Z).await;
    seed_position(&h.db_url, w_char_id, MID_X - 18.0, Z).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let w_token = request_world_token(&h.auth_url, &w_session, w_char_id).await;
    let mut w = WorldClient::start(w_token, &w_session, w_char_id).await;
    pump_both_for(&mut a, &mut w, Duration::from_millis(400)).await;
    let _ = tokio::join!(
        collect_system(&mut a, Duration::from_millis(200)),
        collect_system(&mut w, Duration::from_millis(200)),
    );

    // Steer the walker one Move a tick, pumping both and keeping what the watcher hears,
    // until `done` says the walker has arrived (read off its own Position).
    let mut seq: u32 = 1;
    let mut heard: Vec<ServerWorldMsg> = Vec::new();
    let walk = |dir: Vec3| (dir, Instant::now() + Duration::from_secs(40));
    // The watcher sends nothing of its own while it watches, so it beats its heart
    // (the server reaps a client silent for HEARTBEAT_TIMEOUT).
    let mut next_beat = Instant::now();
    for (dir, arrived) in [
        (
            v(1.0, 0.0, 0.0),
            (|x: f32| x >= MID_X - 1.0) as fn(f32) -> bool,
        ),
        (
            v(-1.0, 0.0, 0.0),
            (|x: f32| x <= MID_X - 15.0) as fn(f32) -> bool,
        ),
    ] {
        let (dir, deadline) = walk(dir);
        let mut at_x = f32::NAN;
        while !arrived(at_x) {
            assert!(
                Instant::now() < deadline,
                "the walk never arrived: x = {at_x}"
            );
            a.send_move(seq, dir);
            seq += 1;
            if Instant::now() >= next_beat {
                w.send_heartbeat();
                next_beat = Instant::now() + Duration::from_secs(2);
            }
            tick_one(&mut a.client, &mut a.transport);
            tick_one(&mut w.client, &mut w.transport);
            while let Some(bytes) = a.client.receive_message(CHANNEL_POSITION) {
                if let Ok((ServerWorldMsg::Position { id, pos, .. }, _)) =
                    bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
                {
                    if id == a_char_id as u64 {
                        at_x = pos.x;
                    }
                }
            }
            w.drain_positions();
            while let Some(bytes) = w.client.receive_message(CHANNEL_SYSTEM) {
                if let Ok((msg, _)) =
                    bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
                {
                    heard.push(msg);
                }
            }
            next_tick().await;
        }
    }
    a.send_move(seq, v(0.0, 0.0, 0.0));
    heard.extend(
        tokio::join!(
            collect_system(&mut a, Duration::from_millis(800)),
            collect_system(&mut w, Duration::from_millis(800)),
        )
        .1,
    );
    let poses: Vec<protocol::world::Pose> = heard
        .iter()
        .filter_map(|m| match m {
            ServerWorldMsg::PlayerPose { id, pose } if *id == a_char_id as u64 => Some(*pose),
            _ => None,
        })
        .collect();
    assert_eq!(
        poses,
        vec![
            protocol::world::Pose::Swimming,
            protocol::world::Pose::Standing
        ],
        "the watcher is told the swim and the climb out"
    );

    a.send_disconnect();
    w.send_disconnect();
    a.pump_for(Duration::from_millis(200)).await;
    w.pump_for(Duration::from_millis(200)).await;
}

// --- Rivers ------------------------------------------------------------------------------

const RIVER_SPEED: f32 = 1.2;

/// The lake's trench as a river: the same ground, 20 m wide water at the same level
/// running down -z at RIVER_SPEED into a still pool at (MID_X, Z - 15).
fn river() -> Terrain {
    let lake = lake();
    let point = |dz: f32| RiverPoint {
        at: [MID_X, Z + dz],
        level: LEVEL,
        speed: RIVER_SPEED,
    };
    let waters = Waters::new(vec![Water {
        name: "the test pool".into(),
        center: [MID_X, Z - 15.0],
        level: LEVEL,
        radius: 5.0,
    }])
    .expect("a valid pool")
    .with_rivers(vec![River {
        name: "the test river".into(),
        width: 20.0,
        points: vec![point(30.0), point(-15.0)],
    }])
    .expect("a valid river");
    lake.with_waters(Arc::new(waters))
}

/// A swimmer in the middle of the river that sends no stroke is carried down it at
/// about the current's speed; then, stroking up it with no Swimming skill, it makes
/// headway (1.75 m/s against 1.2), on the server's word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swimmer_is_carried_down_a_river_and_can_swim_up_it() {
    let h = start_with_terrain(river()).await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "rafter", "Rafta", "Human", "Warrior").await;
    seed_position(&h.db_url, char_id, MID_X, Z + 10.0).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;
    let mut seq: u32 = 1;

    // Up from the bed, where it came in, to the surface (carried as it rises).
    steer(&mut c, &mut seq, v(0.0, 1.0, 0.0), 40).await;
    let up = own_position_now(&mut c, char_id).await;
    assert!(
        (up.y - (LEVEL - FLOAT_DRAFT)).abs() < 0.05,
        "afloat at the floating height: {up:?}"
    );
    // No stroke for forty ticks: carried down the river at the current's speed, not
    // across it. Measured per server tick, between consecutive Positions: the world
    // loop delays a late tick rather than bunching them, so a wall-clock speed reads
    // low on a loaded machine.
    let step = median_step(&mut c, char_id, &mut seq, v(0.0, 0.0, 0.0), 40).await;
    let drifted = own_position_now(&mut c, char_id).await;
    let per_tick = RIVER_SPEED * TICK_DT.as_secs_f32();
    assert!(
        (step - per_tick).abs() < per_tick * 0.1
            && drifted.z < up.z - 1.0
            && (drifted.x - up.x).abs() < 0.05,
        "carried {step} m a tick, not {per_tick}: {up:?} to {drifted:?}"
    );
    // Stroking up it: headway.
    steer(&mut c, &mut seq, v(0.0, 0.0, 1.0), 40).await;
    let swum = own_position_now(&mut c, char_id).await;
    assert!(
        swum.z - drifted.z > 0.5,
        "no headway up the river: {drifted:?} to {swum:?}"
    );
}

/// Enduring Breath: a level 6 Druid on the bed casts it on itself, is told the buff for
/// EverQuest's 18 minutes at level 6, and stays under past its thirty seconds of air with
/// no drowning, told its air coming back to full. It fails on the server before water
/// breathing, which refused the spell as unknown and drowned the Druid at thirty-two
/// seconds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enduring_breath_lets_a_diver_stay_under() {
    let h = start_with_terrain(lake()).await;
    let (session, char_id, stale) =
        provision_client(&h.auth_url, "uBreathy", "Breathy", "Human", "Druid").await;
    seed_position(&h.db_url, char_id, MID_X, Z).await;
    set_char_level(&h.db_url, char_id, 6).await;
    drop(stale);
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;
    for _ in 0..6 {
        tick_one(&mut c.client, &mut c.transport);
        next_tick().await;
    }

    // The bar, then the cast on itself.
    c.send_cast_start("Enduring Breath", 4.0);
    for _ in 0..3 {
        tick_one(&mut c.client, &mut c.transport);
        next_tick().await;
    }
    c.pump_for(Duration::from_millis(4100)).await;
    c.send_cast_spell("Enduring Breath", Some(char_id as u64));
    let snapshot = wait_alive(&mut c, Duration::from_secs(4), |m| {
        matches!(m, ServerWorldMsg::BuffSnapshot { target, buffs }
            if *target == char_id as u64 && buffs.iter().any(|(n, _)| n == "Enduring Breath"))
    })
    .await
    .expect("the buff lands and is told");
    if let ServerWorldMsg::BuffSnapshot { buffs, .. } = snapshot {
        let left = buffs
            .iter()
            .find(|(n, _)| n == "Enduring Breath")
            .map(|(_, r)| *r)
            .unwrap_or_default();
        assert!(
            left > 1_070.0 && left <= 1_080.0,
            "eighteen minutes from a level 6 caster: {left}"
        );
    }
    let cast_at = Instant::now();

    // Past thirty seconds of air and the two seconds to the first hit: no drowning,
    // and the last air it is told is full.
    let last_air = std::cell::Cell::new(None);
    let drowned = wait_alive(&mut c, Duration::from_secs(36), |m| {
        if let Some(air) = air_of(m) {
            last_air.set(Some(air));
        }
        drowning_line(m, DROWN_FIRST_DAMAGE)
    })
    .await;
    assert!(drowned.is_none(), "no drowning under water breathing");
    assert!(
        cast_at.elapsed().as_secs_f32() >= 35.0,
        "the wait ran its length"
    );
    let (air, full) = last_air.get().expect("the air is told while it changes");
    assert!(
        air >= full - 0.01,
        "the air is full under water breathing: {air} of {full}"
    );
}
