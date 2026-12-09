//! The pose relay (the client repo's docs/design/pose_relay.md): the server tells the
//! players who can see a character whether it stands, crouches, sits, swims or flies,
//! worked out from its own state, on a change and at most once per
//! `POSE_RELAY_MIN_INTERVAL`, and a newcomer is told with the spawn. Never the player,
//! never anyone out of view. Each test fails on the server before the relay, which told
//! nobody anything (swimming's is in `swimming.rs`, beside its lake).

use crate::common::*;
use protocol::world::Pose;

/// The poses told about `who`, in the order they came.
fn poses_of(msgs: &[ServerWorldMsg], who: i64) -> Vec<Pose> {
    msgs.iter()
        .filter_map(|m| match m {
            ServerWorldMsg::PlayerPose { id, pose } if *id == who as u64 => Some(*pose),
            _ => None,
        })
        .collect()
}

const STILL: Vec3 = Vec3 {
    x: 0.0,
    y: 0.0,
    z: 0.0,
};

/// A watcher beside a sitter is told Sitting once, and Standing when the sitter steps;
/// the sitter is told nothing about itself, and a player two cells away hears nothing.
/// A forged burst of eight Sit and Stand intents inside the interval reaches the watcher
/// as at most two messages, the last of them the true pose. A crouch flag on a Move is
/// told as Crouching, and its end as Standing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watcher_is_told_a_players_pose_and_nobody_else_is() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "posea", "Sitta", "Human", "Warrior").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "posew", "Watcha", "Human", "Warrior").await;
    let (o_session, o_char_id, _) =
        provision_client(&h.auth_url, "poseo", "Farra", "Human", "Warrior").await;
    // Row z = 80 is clear of every camp; the third player is two cells away, out of view.
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    set_char_pos(&h.db_url, w_char_id, 4.0, 80.0).await;
    set_char_pos(&h.db_url, o_char_id, 248.0, 80.0).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let w_token = request_world_token(&h.auth_url, &w_session, w_char_id).await;
    let mut w = WorldClient::start(w_token, &w_session, w_char_id).await;
    let o_token = request_world_token(&h.auth_url, &o_session, o_char_id).await;
    let mut o = WorldClient::start(o_token, &o_session, o_char_id).await;
    pump_all_for(&mut [&mut a, &mut w, &mut o], Duration::from_millis(400)).await;
    let _ = tokio::join!(
        collect_system(&mut a, Duration::from_millis(200)),
        collect_system(&mut w, Duration::from_millis(200)),
        collect_system(&mut o, Duration::from_millis(200)),
    );

    // Sit: the watcher alone is told.
    a.send_sit();
    let (a_msgs, w_msgs, o_msgs) = tokio::join!(
        collect_system(&mut a, Duration::from_millis(400)),
        collect_system(&mut w, Duration::from_millis(400)),
        collect_system(&mut o, Duration::from_millis(400)),
    );
    assert_eq!(
        poses_of(&w_msgs, a_char_id),
        vec![Pose::Sitting],
        "the watcher sees the sit"
    );
    assert!(
        poses_of(&a_msgs, a_char_id).is_empty(),
        "the sitter is told nothing"
    );
    assert!(
        poses_of(&o_msgs, a_char_id).is_empty(),
        "nobody out of view is told"
    );

    // A step stands the sitter (the movement step's rule): told as Standing.
    let mut seq = 1u32;
    a.send_move(
        seq,
        Vec3 {
            x: 1.0,
            y: 0.0,
            z: 0.0,
        },
    );
    seq += 1;
    tick_one(&mut a.client, &mut a.transport);
    tokio::time::sleep(TICK_DT * 2).await;
    a.send_move(seq, STILL);
    seq += 1;
    let (_, w_msgs) = tokio::join!(
        collect_system(&mut a, Duration::from_millis(600)),
        collect_system(&mut w, Duration::from_millis(600)),
    );
    assert_eq!(
        poses_of(&w_msgs, a_char_id),
        vec![Pose::Standing],
        "the step is told"
    );

    // A forged burst of eight Sit and Stand, about one a tick, ending seated: it spans
    // some 350 ms of the 500 ms interval, so the server may tell its first sit and then
    // nothing more (without the interval, a message for nearly every one of them).
    for i in 0..8 {
        if i % 2 == 0 {
            a.send_stand();
        } else {
            a.send_sit();
        }
        tick_one(&mut a.client, &mut a.transport);
        tokio::time::sleep(TICK_DT).await;
    }
    let (_, w_msgs) = tokio::join!(
        collect_system(&mut a, Duration::from_millis(1200)),
        collect_system(&mut w, Duration::from_millis(1200)),
    );
    let burst = poses_of(&w_msgs, a_char_id);
    assert!(
        !burst.is_empty() && burst.len() <= 2,
        "a burst is at most two messages: {burst:?}"
    );
    assert_eq!(
        burst.last(),
        Some(&Pose::Sitting),
        "and ends on the true pose: {burst:?}"
    );

    // The crouch flag: Crouching while it is held (sitting goes first, so stand first).
    a.send_stand();
    let _ = tokio::join!(
        collect_system(&mut a, Duration::from_millis(700)),
        collect_system(&mut w, Duration::from_millis(700)),
    );
    a.send_move_crouch(seq, STILL, true);
    seq += 1;
    let (_, w_msgs) = tokio::join!(
        collect_system(&mut a, Duration::from_millis(400)),
        collect_system(&mut w, Duration::from_millis(400)),
    );
    assert_eq!(
        poses_of(&w_msgs, a_char_id),
        vec![Pose::Crouching],
        "the crouch is told"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    a.send_move_crouch(seq, STILL, false);
    let (_, w_msgs) = tokio::join!(
        collect_system(&mut a, Duration::from_millis(700)),
        collect_system(&mut w, Duration::from_millis(700)),
    );
    assert_eq!(
        poses_of(&w_msgs, a_char_id),
        vec![Pose::Standing],
        "and its end"
    );

    for c in [&mut a, &mut w, &mut o] {
        c.send_disconnect();
        c.pump_for(Duration::from_millis(200)).await;
    }
}

/// A player who enters the world beside a seated one is told the pose right after the
/// spawn that shows them the sitter, so a late arrival sees a seated player seated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newcomer_is_told_the_pose_with_the_spawn() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "posesit", "Seata", "Human", "Warrior").await;
    let (n_session, n_char_id, _) =
        provision_client(&h.auth_url, "posenew", "Newca", "Human", "Warrior").await;
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    set_char_pos(&h.db_url, n_char_id, 4.0, 80.0).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    a.pump_for(Duration::from_millis(300)).await;
    a.send_sit();
    a.pump_for(Duration::from_millis(300)).await;

    let n_token = request_world_token(&h.auth_url, &n_session, n_char_id).await;
    let mut n = WorldClient::start(n_token, &n_session, n_char_id).await;
    let (_, n_msgs) = tokio::join!(
        collect_system(&mut a, Duration::from_millis(600)),
        collect_system(&mut n, Duration::from_millis(600)),
    );
    let spawn_at = n_msgs.iter().position(
        |m| matches!(m, ServerWorldMsg::EntitySpawn { id, .. } if *id == a_char_id as u64),
    );
    let pose_at = n_msgs.iter().position(
        |m| matches!(m, ServerWorldMsg::PlayerPose { id, pose: Pose::Sitting } if *id == a_char_id as u64),
    );
    let (Some(spawn_at), Some(pose_at)) = (spawn_at, pose_at) else {
        panic!("the newcomer is shown the sitter and told it sits: {spawn_at:?} {pose_at:?}");
    };
    assert!(spawn_at < pose_at, "the pose follows the spawn");
    assert_eq!(
        poses_of(&n_msgs, a_char_id),
        vec![Pose::Sitting],
        "told once"
    );

    a.send_disconnect();
    n.send_disconnect();
    a.pump_for(Duration::from_millis(200)).await;
    n.pump_for(Duration::from_millis(200)).await;
}

/// A GM taking off is told as Flying to the players beside them, and landing with
/// `fly off` as Standing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flier_is_told_as_flying() {
    let h = start_both().await;
    let (g_session, g_char_id, _stale) =
        provision_client(&h.auth_url, "poseflyer", "Flya", "Human", "Warrior").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "poseflywatch", "Looka", "Human", "Warrior").await;
    set_char_pos(&h.db_url, g_char_id, 0.0, 80.0).await;
    set_char_pos(&h.db_url, w_char_id, 4.0, 80.0).await;
    let g_token = gm_world_token(&h.auth_url, &h.db_url, "poseflyer", &g_session, g_char_id).await;
    let mut g = WorldClient::start(g_token, &g_session, g_char_id).await;
    let w_token = request_world_token(&h.auth_url, &w_session, w_char_id).await;
    let mut w = WorldClient::start(w_token, &w_session, w_char_id).await;
    pump_both_for(&mut g, &mut w, Duration::from_millis(400)).await;
    let _ = tokio::join!(
        collect_system(&mut g, Duration::from_millis(200)),
        collect_system(&mut w, Duration::from_millis(200)),
    );

    g.send_gm_command("fly 20");
    let (g_msgs, w_msgs) = tokio::join!(
        collect_system(&mut g, Duration::from_millis(800)),
        collect_system(&mut w, Duration::from_millis(800)),
    );
    assert_eq!(
        poses_of(&w_msgs, g_char_id),
        vec![Pose::Flying],
        "the takeoff is told"
    );
    assert!(
        poses_of(&g_msgs, g_char_id).is_empty(),
        "the flier is told nothing"
    );

    g.send_gm_command("fly off");
    let (_, w_msgs) = tokio::join!(
        collect_system(&mut g, Duration::from_millis(800)),
        collect_system(&mut w, Duration::from_millis(800)),
    );
    assert_eq!(
        poses_of(&w_msgs, g_char_id),
        vec![Pose::Standing],
        "the landing is told"
    );

    g.send_disconnect();
    w.send_disconnect();
    g.pump_for(Duration::from_millis(200)).await;
    w.pump_for(Duration::from_millis(200)).await;
}
