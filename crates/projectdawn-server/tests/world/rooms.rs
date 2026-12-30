//! Life upstairs (the client repo's docs/design/interiors_and_doors.md), in the real
//! town: the compiled ground with the compiled solids on it. Everything the server
//! sets down asks for the floor under the one it belongs to, so what is dropped or
//! dies on an upper floor lies there, and one who leaves the world up there comes
//! back there: never in the shop below, never in the street. That every room is
//! walked to is `world/rooms_content.rs`, in the crate.

use crate::common::*;

/// The counting house's study, over Thalia's bank.
const STUDY: Vec3 = Vec3 {
    x: -843.38,
    y: 7.07,
    z: 768.63,
};

fn on_that_floor(p: Vec3) -> bool {
    (p.y - STUDY.y).abs() < 0.02
}

/// One who enters the world in a room upstairs stands in it; a loaf dropped
/// there lies on its floor; the same body leaves the world and comes back to
/// the same floor by the server's own save; and dead there, its corpse lies
/// there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_happens_upstairs_stays_upstairs() {
    let h = start_in_the_town().await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "lodger", "Lodger", "Human", "Warrior").await;
    let pool = projectdawn_server::db::open(&h.db_url)
        .await
        .expect("open pool");
    projectdawn_server::db::set_account_gm(&pool, "lodger", true)
        .await
        .expect("set is_gm");
    sqlx::query("UPDATE characters SET pos_x = ?1, pos_y = ?2, pos_z = ?3 WHERE id = ?4")
        .bind(STUDY.x)
        .bind(STUDY.y)
        .bind(STUDY.z)
        .bind(char_id)
        .execute(&pool)
        .await
        .expect("seed the position");
    give_char_item(&h.db_url, char_id, "base", 0, BREAD, 3).await;

    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let stood = own_position_now(&mut a, char_id).await;
    assert!(
        on_that_floor(stood) && (stood.x - STUDY.x).hypot(stood.z - STUDY.z) < 0.02,
        "enters the world where it left it: {stood:?}"
    );

    a.send_drop_item("base", 0, 1);
    let dropped = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::LootBagSpawn { .. })
        })
        .await;
    match dropped {
        Some(ServerWorldMsg::LootBagSpawn { pos, .. }) => {
            assert!(on_that_floor(pos), "the loaf fell through: {pos:?}")
        }
        other => panic!("no bag: {other:?}"),
    }

    // A few steps across the room, until the server says it has gone half a
    // metre (of three by the clock a busy machine takes two in one tick),
    // then out of the world and back.
    let mut seq = 1;
    let east = Vec3 {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    };
    for _ in 0..20 {
        let seen = hold_direction(&mut a, &mut seq, char_id, east, 1).await;
        if seen.iter().any(|at| at.x > stood.x + 0.5) {
            break;
        }
    }
    let left_at = own_position_now(&mut a, char_id).await;
    assert!(
        on_that_floor(left_at) && left_at.x > stood.x + 0.5,
        "walks its floor: {left_at:?}"
    );
    a.send_disconnect();
    a.pump_for(Duration::from_millis(400)).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let back = own_position_now(&mut a, char_id).await;
    assert!(
        on_that_floor(back) && (back.x - left_at.x).hypot(back.z - left_at.z) < 0.02,
        "comes back to the floor it left: {back:?}"
    );

    a.send_damage_self(1_000_000);
    let corpse = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::CorpseSpawn { .. })
        })
        .await;
    match corpse {
        Some(ServerWorldMsg::CorpseSpawn { pos, .. }) => assert!(
            on_that_floor(pos) && (pos.x - back.x).hypot(pos.z - back.z) < 0.02,
            "the corpse is not where it died: {pos:?}"
        ),
        other => panic!("no corpse: {other:?}"),
    }
}

/// One who left the world on a deck over deep water enters it on that deck: the
/// ship at the quay, whose planks stand higher than a body there would float. (The
/// login took them for one saved in the water, asked for a height between the deck
/// and the lower waterline, and the whole world went down with it.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_character_left_aboard_the_ship_comes_back_aboard() {
    let h = start_in_the_town().await;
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
