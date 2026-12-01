//! Swimming (the client repo's docs/design/water_and_swimming.md, slice 1): the server
//! carries a body in swimming-depth water between the bed and the floating height. The
//! test boots a server with a lake of its own (`start_with_terrain`) on the row z = 100,
//! north of every camp: a trench along z in a 40 m plate of 2 m cells centred on x = -140,
//! dry ground at 10 m either side, banks, and a bed at 4 m under water whose level is 9 m
//! (so a floating body rides at 7.7 m).
//!
//! It fails on the server before swimming, which walked the body down the bank and along
//! the bed at its run speed, 5 m under the surface.

use crate::common::*;
use projectdawn_server::world::terrain::Terrain;
use projectdawn_server::world::water::{Water, Waters, FLOAT_DRAFT};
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
        tokio::time::sleep(TICK_DT).await;
    }
}

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

/// A walker goes down the bank into the lake and is afloat at the floating height over
/// the middle, not on the bed; a vertical it sends dives it to the bed and no further;
/// it cannot sit there. On dry ground the same vertical moved nobody.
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

    // Nobody sits in swimming-depth water.
    c.send_sit();
    let line = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text == "You cannot sit while swimming.")
        })
        .await;
    assert!(line.is_some(), "the sit is refused with its line");
}
