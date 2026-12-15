//! Falls (docs/design/server_fall_damage.md, slice 1): the server simulates the fall off
//! its own ground and charges the landing. Each test boots a server with a ledge of its
//! own (`start_with_terrain`): a plateau west of x = -140 on the row z = 100, north of
//! every camp, with a near-vertical face (0.5 m cells) and the floor beyond. Every test
//! here fails on the server before this slice, which pinned a player to the ground on
//! every tick and knew no fall.
//!
//! The last two hold the plate's edge (`Terrain::hold_to_plate`): the one place a body
//! may not walk or fall from, since past the mesh there is no map. They fail on the
//! server before the hold, which kept only a flier on the plate.

use crate::common::*;
use projectdawn_server::world::{fall, terrain::Terrain};

const Z: f32 = 100.0;
/// The edge: the plateau runs west of it, the floor east.
const EDGE_X: f32 = -140.0;
/// Where each walker starts, on the plateau, six ticks from the edge.
const START_X: f32 = -141.5;
/// A ledge whose landing takes nearly all of a level 1 Human Warrior's 28 hit points and
/// leaves it alive (27 points), and one that costs far more than it has (346).
const QUIT_LEDGE: f32 = 15.5;
const DEADLY_LEDGE: f32 = 50.0;
const EAST: Vec3 = Vec3 {
    x: 1.0,
    y: 0.0,
    z: 0.0,
};

/// 8 x 8 cells of 0.5 m centred on the edge (x from -142 to -138): the vertices at or
/// west of the edge carry the plateau, the rest the floor, so the face drops the whole
/// height over half a metre; past the grid the ground is the floor. The town, 150 m
/// east, is untouched (the NPC tables stand on the compiled ground).
fn ledge(height: f32) -> Terrain {
    let mut heights = vec![0.0f32; 9 * 9];
    for iz in 0..9 {
        for ix in 0..=4 {
            heights[iz * 9 + ix] = height;
        }
    }
    Terrain::from_heights(8, 0.5, [EDGE_X, 0.0, Z], 0.0, heights).expect("a valid ledge")
}

/// A level 1 Human Warrior standing on the plateau, with the max HP the server told
/// it on entering (a joiner is sent its own pools once).
async fn walker_on_the_plateau(h: &Harness, user: &str) -> (WorldClient, i64, f32) {
    walker_at(h, user, START_X).await
}

/// The same walker entering at (x, Z).
async fn walker_at(h: &Harness, user: &str, x: f32) -> (WorldClient, i64, f32) {
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, user, &format!("{user}a"), "Human", "Warrior").await;
    seed_position(&h.db_url, char_id, x, Z).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;
    let health = c
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::HealthUpdate { id, .. } if *id == char_id as u64),
        )
        .await
        .expect("a joiner is told its own HP");
    let ServerWorldMsg::HealthUpdate { max_hp, .. } = health else {
        unreachable!()
    };
    (c, char_id, max_hp)
}

/// Every message on the system channel for `d`, in the order they arrived.
async fn system_messages(c: &mut WorldClient, d: Duration) -> Vec<ServerWorldMsg> {
    let mut out = Vec::new();
    let end = Instant::now() + d;
    while Instant::now() < end {
        tick_one(&mut c.client, &mut c.transport);
        while let Some(bytes) = c.client.receive_message(CHANNEL_SYSTEM) {
            if let Ok((msg, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                out.push(msg);
            }
        }
        tokio::time::sleep(TICK_DT).await;
    }
    out
}

/// Send Moves east, one a tick, until the server's own Position fan shows the walker
/// past the edge and below the plateau: in the air, on the server's word (a wall-clock
/// count of sends could coalesce under load and leave it grounded).
async fn walk_east_until_airborne(c: &mut WorldClient, char_id: i64, plateau: f32) -> Vec3 {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seq: u32 = 1;
    loop {
        assert!(
            Instant::now() < deadline,
            "the walker never left the plateau in 5 s"
        );
        c.send_move(seq, EAST);
        seq += 1;
        tick_one(&mut c.client, &mut c.transport);
        let mut own: Option<Vec3> = None;
        while let Some(bytes) = c.client.receive_message(CHANNEL_POSITION) {
            if let Ok((ServerWorldMsg::Position { id, pos, .. }, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                if id == char_id as u64 {
                    own = Some(pos);
                }
            }
        }
        if let Some(pos) = own {
            if pos.x > EDGE_X + 0.1 && pos.y < plateau - 0.3 {
                return pos;
            }
        }
        tokio::time::sleep(TICK_DT).await;
    }
}

/// Off a 10 m ledge the landing costs what ten metres cost (10 points: 0.15 times the
/// square of the 8 m past the safe drop), whatever the walker's hit points, says so, and
/// the walker ends on the floor past the face. On the server before falls the walker
/// stepped down the face pinned to the ground and lost nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walk_off_a_ten_metre_ledge_costs_what_ten_metres_cost() {
    let h = start_with_terrain(ledge(10.0)).await;
    let (mut a, a_char_id, max_hp) = walker_on_the_plateau(&h, "ledgewalker").await;
    let mut seq: u32 = 1;
    let before = own_position_now(&mut a, a_char_id).await;
    assert!(
        (before.y - 10.0).abs() < 0.05,
        "entering, the walker stands on the plateau: {before:?}"
    );

    // Eight Moves east: over the edge at the seventh, then the fall while the
    // held direction runs out; a second of falling lands it on the floor.
    walk_dir(&mut a, &mut seq, EAST, 2.0).await;
    let msgs = system_messages(&mut a, Duration::from_secs(2)).await;

    let expected = fall::damage(10.0);
    assert!(
        expected == 10.0 && expected < max_hp,
        "a 10 m drop costs 10 points and a level 1 Warrior lives: {expected} of {max_hp}"
    );
    let line = format!("You hit the ground hard for {} damage.", expected as i64);
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::ChatMessage { text, .. } if *text == line)),
        "the landing is announced ({line}); got {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::HealthUpdate { id, hp, .. }
            if *id == a_char_id as u64 && (hp - (max_hp - expected)).abs() < 0.01)),
        "the HP bar drops by the formula's {expected} of {max_hp}; got {msgs:?}"
    );
    let after = own_position_now(&mut a, a_char_id).await;
    assert!(
        after.y.abs() < 0.05 && after.x > EDGE_X + 0.5,
        "the walker stands on the floor past the face: {after:?}"
    );
}

/// A Quit sent in mid-air changes nothing: the body lingers linkdead, slides down the
/// face, lands on the floor, takes the damage and is saved with it at the reap. On the
/// previous server the clean leave reaped the body at once, in the air, unhurt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quit_in_mid_air_still_takes_the_landing() {
    // High enough to take nearly all of a level 1 Warrior's hit points and
    // leave it alive, so the save can be told from an unhurt one.
    let h = start_with_terrain(ledge(QUIT_LEDGE)).await;
    let (mut a, a_char_id, max_hp) = walker_on_the_plateau(&h, "midairquit").await;
    let in_the_air = walk_east_until_airborne(&mut a, a_char_id, QUIT_LEDGE).await;
    assert!(
        in_the_air.y > QUIT_LEDGE - 6.0,
        "quit early in the fall: {in_the_air:?}"
    );
    a.send_disconnect();
    a.pump_for(Duration::from_millis(200)).await;
    drop(a);

    // The linger, then the reap's save.
    tokio::time::sleep(projectdawn_server::world::LINKDEAD_SECS + Duration::from_secs(6)).await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    let (hp, x, y): (f64, f64, f64) =
        sqlx::query_as("SELECT hp, pos_x, pos_y FROM characters WHERE id = ?1")
            .bind(a_char_id)
            .fetch_one(&pool)
            .await
            .expect("the character row");
    let expected = fall::damage(QUIT_LEDGE);
    assert!(
        expected < max_hp && expected > max_hp * 0.8,
        "the ledge takes most of the walker's hit points and not all: {expected} of {max_hp}"
    );
    // Regen during the linger gives a few points back; the landing took
    // nearly everything.
    assert!(
        (hp as f32) > 0.0 && (hp as f32) < max_hp - expected / 2.0,
        "saved with the landing's damage: hp {hp} of {max_hp}, the landing cost {expected}"
    );
    assert!(
        y.abs() < 0.05 && (x as f32) >= EDGE_X + 0.49,
        "saved on the floor at the foot of the face: ({x:.2}, {y:.2})"
    );
}

/// A fall that costs more than the faller has kills, and the corpse lies where the body
/// landed, on the floor past the face. No height kills by rule: 50 m costs 346 points,
/// which a level 1 Warrior does not have. On the server before falls nobody died of one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fall_to_zero_leaves_the_corpse_where_the_body_landed() {
    let h = start_with_terrain(ledge(DEADLY_LEDGE)).await;
    let (mut a, a_char_id, max_hp) = walker_on_the_plateau(&h, "ledgedeath").await;
    assert!(
        fall::damage(DEADLY_LEDGE) > max_hp,
        "the ledge costs more than the walker has: {} of {max_hp}",
        fall::damage(DEADLY_LEDGE)
    );
    let mut seq: u32 = 1;

    walk_dir(&mut a, &mut seq, EAST, 2.0).await;
    let corpse = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(6), |m| {
            matches!(m, ServerWorldMsg::CorpseSpawn { owner_id, .. } if *owner_id == a_char_id as u64)
        })
        .await
        .expect("the fall kills and the corpse spawns");
    let ServerWorldMsg::CorpseSpawn { pos, .. } = corpse else {
        unreachable!()
    };
    assert!(
        pos.y.abs() < 0.05 && pos.x > EDGE_X + 0.5,
        "the corpse lies on the floor where the body landed: {pos:?}"
    );
}

/// The GM fling tool: a GM flung 12 m on flat ground is put in the air by a Teleport,
/// falls and lands for the formula's damage (15 points) with the line, and one audit
/// row records it. A forged NaN from the GM, and a plain account's fling, move nobody and
/// record nothing. On the server before the tool, nobody was ever flung.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flung_gm_lands_for_the_formulas_damage() {
    let h = start_on_the_floor().await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    let fling_rows = |pool: sqlx::SqlitePool| async move {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM gm_actions WHERE command = 'dev_fling'")
            .fetch_one(&pool)
            .await
            .expect("count dev_fling rows")
    };
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "flinger", "Flinga", "Human", "Warrior").await;
    db::set_account_gm(&pool, "flinger", true)
        .await
        .expect("set is_gm");
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut gm = WorldClient::start(token, &session, char_id).await;
    let health = gm
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::HealthUpdate { id, .. } if *id == char_id as u64),
        )
        .await
        .expect("a joiner is told its own HP");
    let ServerWorldMsg::HealthUpdate { max_hp, .. } = health else {
        unreachable!()
    };
    let is_teleport = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::Teleport { .. });

    // A forged NaN: nothing moves, nothing is recorded.
    gm.send_dev_fling(f32::NAN);
    let msgs = system_messages(&mut gm, Duration::from_millis(600)).await;
    assert!(
        !msgs.iter().any(is_teleport),
        "a NaN flings nobody: {msgs:?}"
    );
    let still = own_position_now(&mut gm, char_id).await;
    assert!(still.y.is_finite() && still.y.abs() < 0.05, "{still:?}");
    assert_eq!(
        fling_rows(pool.clone()).await,
        0,
        "a refused fling writes no row"
    );

    gm.send_dev_fling(12.0);
    let msgs = system_messages(&mut gm, Duration::from_secs(3)).await;
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::Teleport { pos } if (pos.y - 12.0).abs() < 0.05)),
        "the GM is put 12 m up; got {msgs:?}"
    );
    let expected = fall::damage(12.0);
    assert!(expected < max_hp, "the GM lives: {expected} of {max_hp}");
    let line = format!("You hit the ground hard for {} damage.", expected as i64);
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::ChatMessage { text, .. } if *text == line)),
        "the landing is announced ({line}); got {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::HealthUpdate { id, hp, .. }
            if *id == char_id as u64 && (hp - (max_hp - expected)).abs() < 0.01)),
        "the HP bar drops by the formula's {expected} of {max_hp}; got {msgs:?}"
    );
    let landed = own_position_now(&mut gm, char_id).await;
    assert!(
        landed.y.abs() < 0.05,
        "the GM ends on the ground: {landed:?}"
    );
    assert_eq!(fling_rows(pool.clone()).await, 1, "the fling is audited");

    // A plain account's fling is ignored silently. Only meaningful when the
    // process is not in dev mode, where every connection may use dev commands.
    if std::env::var("PD_DEV_CMDS").as_deref() != Ok("1") {
        let (pl_session, pl_char, pl_token) =
            provision_client(&h.auth_url, "flingplain", "Grounda", "Human", "Warrior").await;
        let mut plain = WorldClient::start(pl_token, &pl_session, pl_char).await;
        plain.pump_for(Duration::from_millis(300)).await;
        plain.send_dev_fling(20.0);
        let msgs = system_messages(&mut plain, Duration::from_secs(2)).await;
        assert!(
            !msgs.iter().any(is_teleport),
            "a plain account is not flung: {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text.starts_with("You hit the ground"))),
            "no landing for a plain account: {msgs:?}"
        );
        assert_eq!(
            fling_rows(pool.clone()).await,
            1,
            "a plain account's fling writes no row"
        );
    }
}

/// The plate's edge, on a ground of its own: 8 x 8 cells of 1 m centred on the same spot
/// (x from -144 to -136), an upper shelf west of x = -140 and a lower one east of
/// x = -139, both well over the floor that lies past the mesh on every side. The zone's
/// own plate ends the same way: mountains at its edge, the floor past them.
const SHELF_EAST: f32 = -136.0;
const SHELF_UPPER: f32 = 20.0;
const SHELF_LOWER: f32 = 6.0;

fn shelf() -> Terrain {
    let mut heights = vec![SHELF_LOWER; 9 * 9];
    for iz in 0..9 {
        for ix in 0..=4 {
            heights[iz * 9 + ix] = SHELF_UPPER;
        }
    }
    Terrain::from_heights(8, 1.0, [EDGE_X, 0.0, Z], 0.0, heights).expect("a valid shelf")
}

/// Send Moves along `dir`, one a tick, reading the server's Position fan as they go (a
/// walk of seconds left unread fills the unreliable channel).
async fn walk_reading(c: &mut WorldClient, seq: &mut u32, dir: Vec3, ticks: u32) {
    for _ in 0..ticks {
        c.send_move(*seq, dir);
        *seq += 1;
        tick_one(&mut c.client, &mut c.transport);
        c.drain_positions();
        tokio::time::sleep(TICK_DT).await;
    }
}

fn hit_the_ground(msgs: &[ServerWorldMsg]) -> Vec<String> {
    system_lines(msgs)
        .into_iter()
        .filter(|l| l.starts_with("You hit the ground"))
        .collect()
}

/// A walk to the plate's edge ends at the edge: the walker stands there on the mesh,
/// unhurt, and a step at an angle runs along it. On the previous server only a flier was
/// held to the plate; on foot a step past the mesh was an ordinary step downhill, so the
/// walker dropped the 6 m to the floor outside the map and paid for the landing (on the
/// zone's own ground the drop is the edge mountains' whole height: a GM's corpse lay out
/// there on 2026-11-30, where nobody could reach it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walk_to_the_plates_edge_ends_at_the_edge() {
    let h = start_with_terrain(shelf()).await;
    let (mut a, a_char_id, max_hp) = walker_at(&h, "edgewalker", SHELF_EAST - 1.5).await;
    let mut seq: u32 = 1;
    let before = own_position_now(&mut a, a_char_id).await;
    assert!(
        (before.y - SHELF_LOWER).abs() < 0.05,
        "entering, the walker stands on the lower shelf: {before:?}"
    );

    // Two seconds east: 10 m of walking with 1.5 m of plate to walk on.
    walk_reading(&mut a, &mut seq, EAST, 40).await;
    let msgs = system_messages(&mut a, Duration::from_millis(1500)).await;
    let at_the_edge = own_position_now(&mut a, a_char_id).await;
    assert!(
        (at_the_edge.x - SHELF_EAST).abs() < 0.01 && (at_the_edge.y - SHELF_LOWER).abs() < 0.05,
        "held at the plate's edge, on the mesh: {at_the_edge:?}"
    );
    assert_eq!(
        hit_the_ground(&msgs),
        Vec::<String>::new(),
        "nobody fell: {msgs:?}"
    );
    assert!(
        !msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::HealthUpdate { id, hp, .. }
            if *id == a_char_id as u64 && *hp < max_hp - 0.01)),
        "and nobody was hurt: {msgs:?}"
    );

    // At an angle the part of the step along the edge is still taken.
    let north_east = Vec3 {
        x: 0.707,
        y: 0.0,
        z: 0.707,
    };
    walk_reading(&mut a, &mut seq, north_east, 8).await;
    let along = own_position_now(&mut a, a_char_id).await;
    assert!(
        (along.x - SHELF_EAST).abs() < 0.01 && along.z > Z + 1.0,
        "the walker slid north along the edge: {along:?}"
    );
    assert!(
        (along.y - SHELF_LOWER).abs() < 0.05,
        "still on the mesh: {along:?}"
    );
}

/// A body falling toward the plate's edge comes down at the edge, on the map. The walker
/// steps off the upper shelf heading east and keeps the heading all the way down: the
/// 14 m fall takes 24 ticks and the edge is 16 ticks of travel away. It lands on the
/// lower shelf at the edge for a 14 m landing. On the server before the hold it crossed
/// the edge in the air and came down on the floor past the mesh, 20 m below where it
/// began.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fall_toward_the_plates_edge_lands_on_the_plate() {
    let h = start_with_terrain(shelf()).await;
    let (mut a, a_char_id, max_hp) = walker_at(&h, "edgefaller", START_X).await;
    let mut seq: u32 = 1;
    let before = own_position_now(&mut a, a_char_id).await;
    assert!(
        (before.y - SHELF_UPPER).abs() < 0.05,
        "entering, the walker stands on the upper shelf: {before:?}"
    );

    // Six ticks to the lip, twenty-four of falling, and some to spare.
    walk_reading(&mut a, &mut seq, EAST, 60).await;
    let msgs = system_messages(&mut a, Duration::from_millis(1500)).await;
    let landed = own_position_now(&mut a, a_char_id).await;
    assert!(
        (landed.x - SHELF_EAST).abs() < 0.01 && (landed.y - SHELF_LOWER).abs() < 0.05,
        "landed at the plate's edge, on the lower shelf: {landed:?}"
    );
    let expected = fall::damage(SHELF_UPPER - SHELF_LOWER);
    assert!(
        expected > 0.0 && expected < max_hp,
        "a 14 m landing hurts and is survived: {expected} of {max_hp}"
    );
    assert_eq!(
        hit_the_ground(&msgs),
        vec![format!(
            "You hit the ground hard for {} damage.",
            expected as i64
        )],
        "one landing, from the upper shelf to the lower: {msgs:?}"
    );
}
