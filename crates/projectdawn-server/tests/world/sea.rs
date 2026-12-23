//! The sea (the client repo's docs/design/coast_and_ocean.md, slice 1), on the compiled
//! ground with the compiled waters: the Sundered Bay in the zone's south-west corner,
//! level 0, its beach shelving into it. These tests run where the zone's own sea is,
//! 700 m and more from every camp.
//!
//! A walker goes down the beach into the bay, is afloat, dives to the bay floor and is
//! short of air there (the sea is water like a lake); one that dies afloat leaves its
//! corpse on the floor under it, no deeper than the 20 m a swimmer with no skill reaches.
//! And a land mob chasing a swimmer stops at the swimming depth line and evades, gives
//! up and goes home (rule C5): the sea is a way out of a fight, never a place to kill
//! from. Each fails on the server before the sea, which read the bay as dry ground at 0.
//! And a swimmer sits afloat far out in the open sea and never tires (2026-12-17).

use crate::common::*;
use crate::height::{assert_gave_up_and_went_home, nuke_from_a_lip};
use projectdawn_server::world::terrain::{compiled, Terrain};
use projectdawn_server::world::water::{AIR_SECS_UNSKILLED, FLOAT_DRAFT};

/// The line the walker takes, world x: straight south (+z) down the beach.
const LINE_X: f32 = -1200.0;
/// The most a corpse inside the open sea line may lie under the surface (decision 5).
const BAY_DEEPEST: f32 = 20.0;

fn sea_ground() -> Terrain {
    compiled().clone()
}

/// The sea's level: sea level, 0.
const LEVEL: f32 = 0.0;

/// Along the line, the first z where the ground is under the sea's level, and the first
/// where a body would float (the water deeper than its draft). Read from the ground
/// alone, so a server that does not know the sea fails at what it does, not here.
fn waterline(t: &Terrain) -> (f32, f32) {
    let mut wet = None;
    let mut z = 650.0;
    while z < 900.0 {
        let ground = t.ground(LINE_X, z);
        if wet.is_none() && ground < LEVEL {
            wet = Some(z);
        }
        if LEVEL - ground > FLOAT_DRAFT {
            return (wet.expect("the beach is wet before it is deep"), z);
        }
        z += 0.5;
    }
    panic!("no swimming depth on the line x = {LINE_X}");
}

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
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

fn air_of(m: &ServerWorldMsg) -> Option<f32> {
    match m {
        ServerWorldMsg::BreathUpdate { air_secs, .. } => Some(*air_secs),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walker_wades_into_the_bay_swims_dives_and_sinks() {
    let t = sea_ground();
    let (wet, deep) = waterline(&t);
    assert!(
        t.waters()
            .seas()
            .iter()
            .any(|s| s.level == LEVEL && s.contains(LINE_X, deep)),
        "the line runs into the sea, at sea level"
    );
    let h = start_with_terrain(t.clone()).await;
    let user = "useasw";
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, user, "Seawalka", "Human", "Warrior").await;
    seed_position(&h.db_url, char_id, LINE_X, wet - 12.0).await;
    // A GM only for the damage that ends the test; nothing here flies.
    let token = gm_world_token(&h.auth_url, &h.db_url, user, &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;
    let mut seq: u32 = 1;

    let dry = own_position_now(&mut c, char_id).await;
    assert!(
        dry.y >= 0.0 && (dry.y - t.ground(dry.x, dry.z)).abs() < 0.05,
        "entering on the dry beach: {dry:?}"
    );

    // South down the beach, wading, and out past where a body floats to where the head
    // goes under on the floor (a metre deeper than the draft): never under the ground
    // on the way.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut at = dry;
    while at.z < deep + 4.0 || t.ground(at.x, at.z) > -FLOAT_DRAFT - 1.0 {
        assert!(
            Instant::now() < deadline,
            "never reached swimming depth: {at:?}"
        );
        steer(&mut c, &mut seq, v(0.0, 0.0, 1.0), 5).await;
        at = own_position_now(&mut c, char_id).await;
        assert!(
            at.y >= t.ground(at.x, at.z) - 0.05,
            "under the ground on the way in: {at:?}"
        );
    }
    let float = LEVEL - FLOAT_DRAFT;
    assert!(
        (at.y - float).abs() < 0.05,
        "afloat at the sea's floating height: {at:?}"
    );

    // Down to the bay floor and no further.
    steer(&mut c, &mut seq, v(0.0, -1.0, 0.0), 60).await;
    let dived = own_position_now(&mut c, char_id).await;
    let floor = t.ground(dived.x, dived.z);
    assert!(
        (dived.y - floor).abs() < 0.05 && floor < -FLOAT_DRAFT,
        "dived to the bay floor, not under it (floor {floor}): {dived:?}"
    );
    // The head is under: the air runs down, as in any water.
    let short = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
            air_of(m).is_some_and(|a| a < AIR_SECS_UNSKILLED - 1.0)
        })
        .await;
    assert!(short.is_some(), "the air runs down on the bay floor");

    // Up again, and a death afloat: the corpse lies on the floor under the body, within
    // reach of a swimmer with no skill.
    steer(&mut c, &mut seq, v(0.0, 1.0, 0.0), 80).await;
    let afloat = own_position_now(&mut c, char_id).await;
    assert!(
        (afloat.y - float).abs() < 0.05,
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
        let bed = t.ground(pos.x, pos.z);
        assert!(
            (pos.y - bed).abs() < 0.05 && (pos.x - afloat.x).abs() < 0.5,
            "the corpse lies on the bay floor under where the body floated: {pos:?}"
        );
        assert!(
            -pos.y <= BAY_DEEPEST,
            "and no deeper than a swimmer reaches: {pos:?}"
        );
    }
}

/// A Cleric afloat a few metres past the swimming depth line Smites a dummy a GM spawns
/// in the shallows: the dummy wades to the line, is held there (a land mob never steps
/// into swimming depth), evades, gives up after `MOB_STUCK_SECS` and walks home to heal,
/// and never reaches the Cleric. On the server before the sea the bay was dry ground at
/// 0 and the dummy walked out to the Cleric.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mob_chasing_a_swimmer_stops_at_the_waterline_and_gives_up() {
    let t = sea_ground();
    let (wet, deep) = waterline(&t);
    let float = LEVEL - FLOAT_DRAFT;
    let h = start_with_terrain(t.clone()).await;
    // The GM stands in the shallows; its dev spawn lands 3 m north of it (yaw 0 faces
    // -z), wading, a few metres from the line.
    let watch_z = deep - 3.0;
    assert!(
        t.ground(LINE_X, watch_z - 3.0) < 0.0 && watch_z - 3.0 > wet,
        "the dummy is spawned wading"
    );
    let run = nuke_from_a_lip(
        &h,
        "sea",
        (LINE_X, watch_z),
        (LINE_X, deep + 8.0),
        float - 0.5,
        Some(float),
        None,
    )
    .await;
    let lowest = run
        .positions
        .iter()
        .map(|(_, p)| t.ground(p.x, p.z))
        .fold(f32::INFINITY, f32::min);
    assert!(
        lowest >= -FLOAT_DRAFT - 0.05,
        "the dummy never stood in swimming depth: down to ground {lowest:.2}"
    );
    let southmost = run
        .positions
        .iter()
        .map(|(_, p)| p.z)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        southmost > deep - 2.0,
        "the dummy came to the waterline: z = {southmost:.2} (the line at {deep})"
    );
    assert_gave_up_and_went_home(&run);
}

// --- The open sea tires nobody -----------------------------------------------------------

/// A point well out in the open sea on the compiled sea, world z, along `OPEN_X`.
const OPEN_Z: f32 = 1600.0;
const OPEN_X: f32 = -1300.0;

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

/// Swimming never tires a body with its head out, the open sea included (EverQuest's and
/// Monsters and Memories' rule; the user, 2026-12-17, reversing the fatigue of 2026-12-15).
/// A swimmer afloat far out in the open sea sits down there and stays seated for longer
/// than a full breath lasts: it is never told its bar is short, never drowns, and a /camp,
/// which needs the server's seated flag, is accepted. Fails with the open sea's fatigue
/// put back (the bar runs down and the drowning begins inside 35 seconds) and with the
/// old refusal of a sit in the water.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swimmer_sits_afloat_in_the_open_sea_and_never_tires() {
    let t = sea_ground();
    assert!(
        t.waters().in_open_sea(OPEN_X, OPEN_Z) && t.float_height(OPEN_X, OPEN_Z).is_some(),
        "the open sea at ({OPEN_X}, {OPEN_Z})"
    );
    let h = start_with_terrain(t.clone()).await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "useafar", "Seafara", "Human", "Warrior").await;
    seed_position(&h.db_url, char_id, OPEN_X, OPEN_Z).await;
    {
        let pool = projectdawn_server::db::open(&h.db_url)
            .await
            .expect("open pool");
        sqlx::query("UPDATE characters SET pos_y = ?1 WHERE id = ?2")
            .bind(LEVEL - FLOAT_DRAFT)
            .bind(char_id)
            .execute(&pool)
            .await
            .expect("seed the height");
    }
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;

    let at = own_position_now(&mut c, char_id).await;
    assert!(
        (at.y - (LEVEL - FLOAT_DRAFT)).abs() < 0.05,
        "afloat in the open sea: {at:?}"
    );
    c.send_sit();
    let tired = wait_alive(&mut c, Duration::from_secs(35), |m| match m {
        ServerWorldMsg::BreathUpdate {
            air_secs,
            full_secs,
            fatigue,
        } => *fatigue || air_secs < full_secs,
        ServerWorldMsg::ChatMessage { text, .. } => {
            text.starts_with("You are drowning!") || text == "You cannot sit while swimming."
        }
        _ => false,
    })
    .await;
    assert!(
        tired.is_none(),
        "tired or refused in the open sea: {tired:?}"
    );

    c.send_camp();
    let camp = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::CampUpdate { active: true, .. })
        })
        .await;
    assert!(camp.is_some(), "seated afloat, /camp is accepted");
    c.send_disconnect();
    c.pump_for(Duration::from_millis(200)).await;
}

/// The ship lies at Coldrun's quay in four metres of water: her deck is over the
/// height a swimmer floats at there, and a character that logged out on it comes back
/// on it. Before, that login ended the world for everyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_character_left_aboard_the_ship_comes_back_aboard() {
    let h = start_in_the_zone().await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "sailor", "Sailor", "Human", "Warrior").await;
    let pool = projectdawn_server::db::open(&h.db_url)
        .await
        .expect("open pool");
    sqlx::query("UPDATE characters SET pos_x = -817.7, pos_y = 2.7, pos_z = 834.1 WHERE id = ?1")
        .bind(char_id)
        .execute(&pool)
        .await
        .expect("seed the position");
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let stood = own_position_now(&mut a, char_id).await;
    assert!(
        (stood.x + 817.7).hypot(stood.z - 834.1) < 0.02 && (stood.y - 2.7).abs() < 0.02,
        "not where it left the world: {stood:?}"
    );
}
