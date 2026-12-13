//! Player flight (the client repo's docs/design/player_flight.md): a plain account uses a
//! flying mount's item and the server flies them, the rider and the players in view told
//! the mount; a rider is let down only near the ground; a rider who drops the mount's item
//! in the air is set down at their landing spot and pays for the height; a quick second
//! mount waits. Every test here fails on the server before
//! player flight, where a mount item was eaten or refused.

use crate::common::*;

const ZERO: Vec3 = Vec3 {
    x: 0.0,
    y: 0.0,
    z: 0.0,
};
const UP: Vec3 = Vec3 {
    x: 0.0,
    y: 1.0,
    z: 0.0,
};
const DOWN: Vec3 = Vec3 {
    x: 0.0,
    y: -1.0,
    z: 0.0,
};
const FEATHER: &str = "res://data/loot/items/griffon_feather.tres";

/// The mounts told about `who`, in order: (kind, speed).
fn mounts_of(msgs: &[ServerWorldMsg], who: i64) -> Vec<(String, f32)> {
    msgs.iter()
        .filter_map(|m| match m {
            ServerWorldMsg::PlayerMount { id, kind, speed } if *id == who as u64 => {
                Some((kind.clone(), *speed))
            }
            _ => None,
        })
        .collect()
}

fn says(msgs: &[ServerWorldMsg], prefix: &str) -> bool {
    system_lines(msgs).iter().any(|l| l.starts_with(prefix))
}

/// Steer along `dir` for `ticks` Moves, then a zero Move.
async fn steer(c: &mut WorldClient, seq: &mut u32, dir: Vec3, ticks: u32) {
    for _ in 0..ticks {
        c.send_move(*seq, dir);
        *seq += 1;
        tick_one(&mut c.client, &mut c.transport);
        c.drain_positions();
        tokio::time::sleep(TICK_DT).await;
    }
    c.send_move(*seq, ZERO);
    *seq += 1;
    c.pump_for(Duration::from_millis(150)).await;
}

/// Wait up to 3 s for a system line beginning `prefix`, keeping everything seen.
async fn until_says(c: &mut WorldClient, prefix: &str) -> Vec<ServerWorldMsg> {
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

/// A rider and a watcher beside them: the feather takes the rider up and the watcher is
/// told the griffon; getting off high is refused, low is let, and both are told; a mount
/// straight after waits; the feather dropped in the air drops the rider, who falls.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rider_takes_to_the_air_on_a_mount_and_lands_near_the_ground() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "ridera", "Riddo", "Human", "Warrior").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "riderw", "Watto", "Human", "Warrior").await;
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
    assert!(own_position_now(&mut a, a_char_id).await.y.abs() < 0.05);

    // The feather: on, told to both, the feather still in the bag.
    a.send_use_consumable_base(0);
    let (a_msgs, w_msgs) = tokio::join!(
        until_says(&mut a, "You climb onto your Griffon Feather"),
        collect_system(&mut w, Duration::from_millis(1_000)),
    );
    assert_eq!(
        mounts_of(&a_msgs, a_char_id),
        vec![("griffon".to_string(), 16.0)]
    );
    assert_eq!(
        mounts_of(&w_msgs, a_char_id),
        vec![("griffon".to_string(), 16.0)]
    );
    assert!(
        !a_msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::InventoryDelta { .. })),
        "the feather is not used up: {a_msgs:?}"
    );

    // Up at the mount's speed: 16 m/s for ten ticks is 8 m.
    steer(&mut a, &mut seq, UP, 10).await;
    let high = own_position_now(&mut a, a_char_id).await;
    assert!((high.y - 8.0).abs() < 1.0, "flew up 8 m: {high:?}");

    // Too high to get off.
    a.send_dismount();
    let msgs = until_says(&mut a, "You are too high").await;
    assert!(
        mounts_of(&msgs, a_char_id).is_empty(),
        "still riding: {msgs:?}"
    );

    // Down to the ground and off; both told.
    steer(&mut a, &mut seq, DOWN, 20).await;
    tokio::time::sleep(Duration::from_millis(1_000)).await; // past the change cooldown
    a.send_dismount();
    let (a_msgs, w_msgs) = tokio::join!(
        until_says(&mut a, "You land."),
        collect_system(&mut w, Duration::from_millis(1_000)),
    );
    assert_eq!(mounts_of(&a_msgs, a_char_id), vec![(String::new(), 0.0)]);
    assert_eq!(mounts_of(&w_msgs, a_char_id), vec![(String::new(), 0.0)]);

    // Straight back on: wait a moment.
    a.send_use_consumable_base(0);
    let msgs = until_says(&mut a, "You must wait a moment.").await;
    assert!(mounts_of(&msgs, a_char_id).is_empty(), "{msgs:?}");
    steer(&mut a, &mut seq, UP, 10).await;
    assert!(
        own_position_now(&mut a, a_char_id).await.y.abs() < 0.05,
        "on foot again"
    );

    // On again; up some 6.5 m; the feather dropped in the air: off, set down on the
    // last spot the rider could have been let down on (here, the ground under them),
    // and charged the fall from their height (a few points). Never a fall from where
    // they were, which a body could steer onto a perch.
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    a.send_use_consumable_base(0);
    until_says(&mut a, "You climb onto").await;
    steer(&mut a, &mut seq, UP, 8).await;
    a.send_drop_item("base", 0, 1);
    let msgs = until_says(&mut a, "You hit the ground hard").await;
    assert!(says(&msgs, "Your mount is gone, and you fall!"), "{msgs:?}");
    assert!(
        msgs.iter().any(|m| matches!(
            m,
            ServerWorldMsg::HealthUpdate { id, hp, max_hp } if *id == a_char_id as u64 && *hp < *max_hp
        )),
        "the height cost hit points: {msgs:?}"
    );
    assert_eq!(mounts_of(&msgs, a_char_id), vec![(String::new(), 0.0)]);
    let put_down = msgs
        .iter()
        .find_map(|m| match m {
            ServerWorldMsg::Teleport { pos } => Some(*pos),
            _ => None,
        })
        .expect("set down at the landing spot");
    assert!(
        put_down.y.abs() < 0.05 && put_down.x.abs() < 0.5 && (put_down.z - 80.0).abs() < 0.5,
        "set down on the ground under the rider: {put_down:?}"
    );
    a.pump_for(Duration::from_millis(500)).await;
    let landed = own_position_now(&mut a, a_char_id).await;
    assert!(landed.y.abs() < 0.05, "on the ground: {landed:?}");
}

/// A newcomer who arrives while a rider is in the air is shown the mount with the spawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newcomer_sees_a_rider_on_their_mount() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "riderb", "Rodda", "Human", "Warrior").await;
    let (w_session, w_char_id, _) =
        provision_client(&h.auth_url, "riderc", "Newbo", "Human", "Warrior").await;
    set_char_pos(&h.db_url, a_char_id, 0.0, 80.0).await;
    set_char_pos(&h.db_url, w_char_id, 4.0, 80.0).await;
    give_char_item(&h.db_url, a_char_id, "base", 3, FEATHER, 1).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    a.pump_for(Duration::from_millis(400)).await;
    a.send_use_consumable_base(3);
    until_says(&mut a, "You climb onto").await;
    let w_token = request_world_token(&h.auth_url, &w_session, w_char_id).await;
    let mut w = WorldClient::start(w_token, &w_session, w_char_id).await;
    let w_msgs = collect_system(&mut w, Duration::from_millis(1_000)).await;
    assert_eq!(
        mounts_of(&w_msgs, a_char_id),
        vec![("griffon".to_string(), 16.0)]
    );
}
