//! Decks (the client repo's docs/design/vehicles.md, slice 1c): a passenger walks about
//! on an airship while its owner flies it. Where they are on the deck answers to their
//! own Moves and nothing the ship does; everyone in view is told it in the ship's frame; a
//! Move made for another place moves nobody; seats are taken from beside them; and
//! whoever leaves goes down the nearest gangway. Every test here fails on the server
//! before decks, which put everyone aboard in a seat and refused the rest.

use crate::common::*;
use crate::vehicles::*;
use protocol::world::ANY_SEAT;
use std::f32::consts::PI;

const BELL: &str = "res://data/loot/items/airship_bell.tres";
/// The airship's row (data/vehicles.toml), as these tests read it: its deck's height
/// over the hull's base, and its starboard gangway's two ends.
const FLOOR: f32 = 1.6;
const DECK_END: (f32, f32) = (1.8, 3.0);
const FOOT: (f32, f32) = (4.3, 3.0);
/// Where the ship is rung for: clear of every camp.
const BERTH: (f32, f32) = (0.0, 80.0);
/// Toward the bow.
const FORWARD: Vec3 = Vec3 {
    x: 0.0,
    y: 0.0,
    z: -1.0,
};
const AFT: Vec3 = Vec3 {
    x: 0.0,
    y: 0.0,
    z: 1.0,
};

/// Where the last `PlayerAboard` about `who` puts them on a deck: (vehicle, deck place).
fn on_deck_at(msgs: &[ServerWorldMsg], who: i64) -> Option<(u64, Vec3)> {
    msgs.iter().rev().find_map(|m| match m {
        ServerWorldMsg::PlayerAboard {
            id,
            vehicle: Some(v),
            seat: ON_DECK,
            deck_pos,
            ..
        } if *id == who as u64 => Some((*v, *deck_pos)),
        _ => None,
    })
}

/// The newest place on a deck fanned for `who`, read over about a second: (vehicle, place,
/// facing).
async fn deck_place_now(c: &mut WorldClient, who: i64) -> (u64, Vec3, f32) {
    c.drain_positions();
    let deadline = Instant::now() + Duration::from_millis(1_000);
    let mut last = None;
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        match c
            .wait_for(
                CHANNEL_POSITION,
                left,
                |m| matches!(m, ServerWorldMsg::PassengerPosition { id, .. } if *id == who as u64),
            )
            .await
        {
            Some(ServerWorldMsg::PassengerPosition {
                vehicle,
                deck_pos,
                deck_yaw,
                ..
            }) => last = Some((vehicle, deck_pos, deck_yaw)),
            _ => break,
        }
    }
    last.unwrap_or_else(|| panic!("nobody is told where {who} is on the deck"))
}

fn near(a: Vec3, x: f32, y: f32, z: f32, within: f32) -> bool {
    (a.x - x).abs() <= within && (a.y - y).abs() <= 0.02 && (a.z - z).abs() <= within
}

/// Walk `walker` along `dir` (in the deck's frame) for `ticks` Moves while `pilot` steers
/// along `helm`, then both hold.
async fn walk_under_way(
    walker: (&mut WorldClient, &mut u32),
    dir: Vec3,
    pilot: (&mut WorldClient, &mut u32),
    helm: Vec3,
    ticks: u32,
) {
    let (w, wseq) = walker;
    let (p, pseq) = pilot;
    for tick in 0..=ticks {
        let on = tick < ticks;
        w.send_move(*wseq, if on { dir } else { ZERO });
        p.send_move(*pseq, if on { helm } else { ZERO });
        *wseq += 1;
        *pseq += 1;
        tick_one(&mut w.client, &mut w.transport);
        tick_one(&mut p.client, &mut p.transport);
        w.drain_positions();
        p.drain_positions();
        next_tick().await;
    }
    pump_both_for(w, p, Duration::from_millis(200)).await;
}

/// An airship on the ground at `BERTH` with its owner at the helm and a passenger just
/// come aboard, and a third player on the ground beside it. Returns (harness, owner,
/// passenger, third, their ids in that order, the ship's id).
async fn airship_with_a_passenger(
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
        provision_client(&h.auth_url, names[0], "Skippa", "Human", "Warrior").await;
    let (p_session, p_char_id, _) =
        provision_client(&h.auth_url, names[1], "Strolla", "Human", "Cleric").await;
    let (c_session, c_char_id, _) =
        provision_client(&h.auth_url, names[2], "Landa", "Human", "Warrior").await;
    let (x, z) = BERTH;
    set_char_pos(&h.db_url, a_char_id, x, z).await;
    // At the foot of the starboard gangway, and beyond it.
    set_char_pos(&h.db_url, p_char_id, x + FOOT.0, z + FOOT.1).await;
    set_char_pos(&h.db_url, c_char_id, x + 14.0, z).await;
    give_char_item(&h.db_url, a_char_id, "base", 0, BELL, 1).await;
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
    a.send_use_consumable_base(0);
    let (a_msgs, p_msgs, _) = tokio::join!(
        until_says(&mut a, "You take the helm of your Airship"),
        collect_system(&mut p, Duration::from_millis(1_000)),
        collect_system(&mut c, Duration::from_millis(1_000)),
    );
    let shown = vehicle_spawns(&p_msgs);
    assert_eq!(shown.len(), 1, "the airship is shown: {p_msgs:?}");
    let vid = shown[0].0;
    assert_eq!(shown[0].1, "airship");
    assert_eq!(aboard_of(&a_msgs, a_char_id), vec![(Some(vid), 0)]);

    // Up the gangway: on the deck at its head, and everyone is told where.
    p.send_board(vid, ANY_SEAT);
    let (p_msgs, a_msgs, c_msgs) = tokio::join!(
        until_says(&mut p, "You come aboard the Airship."),
        collect_system(&mut a, Duration::from_millis(1_000)),
        collect_system(&mut c, Duration::from_millis(1_000)),
    );
    for msgs in [&p_msgs, &a_msgs, &c_msgs] {
        let (on, at) = on_deck_at(msgs, p_char_id)
            .unwrap_or_else(|| panic!("told they came aboard: {msgs:?}"));
        assert!(
            on == vid && near(at, DECK_END.0, FLOOR, DECK_END.1, 1e-3),
            "at the head of the gangway: {at:?}"
        );
    }
    (h, a, p, c, [a_char_id, p_char_id, c_char_id], vid)
}

/// The passenger walks the deck while the owner climbs and flies on: their place on it is
/// what their own Moves make it, to the centimetre, whatever the ship does; the owner and
/// the player on the ground are told the same place; and they are fanned no Position.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_passenger_walks_the_deck_while_the_ship_flies() {
    let (_h, mut a, mut p, mut c, [_, p_char_id, _], vid) =
        airship_with_a_passenger(["dekwalka", "dekwalkp", "dekwalkc"]).await;
    let (mut aseq, mut pseq) = (1u32, 1u32);

    // Parked: forward along the starboard side, past the cabin. Twelve ticks at a run are
    // three metres.
    walk_under_way((&mut p, &mut pseq), FORWARD, (&mut a, &mut aseq), ZERO, 12).await;
    beat(&mut [&mut a, &mut c]);
    let (on, parked, _) = deck_place_now(&mut p, p_char_id).await;
    assert!(
        on == vid && (parked.x - DECK_END.0).abs() < 0.02 && (parked.y - FLOOR).abs() < 1e-3,
        "forward along the deck: {parked:?}"
    );
    assert!(
        (parked.z - (DECK_END.1 - 3.0)).abs() <= 0.51,
        "about three metres on: {parked:?}"
    );

    // Back again while the ship climbs and flies on: the same walk, the same place it began
    // at (the rail and the raised deck's step hold the end of it), and the ship is
    // elsewhere.
    let (before, _) = vehicle_position_now(&mut a, vid).await;
    let up_and_on = Vec3 {
        x: 0.0,
        y: 0.7,
        z: -0.7,
    };
    beat(&mut [&mut p, &mut c]);
    walk_under_way((&mut p, &mut pseq), AFT, (&mut a, &mut aseq), up_and_on, 6).await;
    beat(&mut [&mut p, &mut c]);
    let (now, _) = vehicle_position_now(&mut a, vid).await;
    assert!(
        now.y - before.y > 2.0 && before.z - now.z > 2.0,
        "the ship climbed and went on: {before:?} to {now:?}"
    );
    let (_, back, _) = deck_place_now(&mut p, p_char_id).await;
    assert!(
        (back.x - parked.x).abs() < 1e-3
            && (back.y - FLOOR).abs() < 1e-3
            && (back.z - parked.z - 1.5).abs() <= 0.51,
        "a metre and a half back, and carried nowhere by the climb: {parked:?} to {back:?}"
    );
    // Holding still under way: not a millimetre.
    beat(&mut [&mut a, &mut c]);
    walk_under_way(
        (&mut p, &mut pseq),
        ZERO,
        (&mut a, &mut aseq),
        up_and_on,
        20,
    )
    .await;
    beat(&mut [&mut a, &mut c]);
    let (_, held, _) = deck_place_now(&mut p, p_char_id).await;
    assert!(
        near(held, back.x, back.y, back.z, 1e-4),
        "standing on a deck under way: {back:?} to {held:?}"
    );

    // The owner and the player on the ground are told the same place, in the ship's own
    // frame, and nobody is told a Position for them.
    for watcher in [&mut a, &mut c] {
        let (on, seen, _) = deck_place_now(watcher, p_char_id).await;
        assert!(
            on == vid && near(seen, held.x, held.y, held.z, 1e-4),
            "a watcher is told {seen:?}, not {held:?}"
        );
    }
    assert!(
        own_position(&mut p, p_char_id).await.is_none(),
        "someone on a deck has no Position of their own"
    );
}

/// A Move says what its sender stands on. One made for the ground, or for a seat, moves
/// nobody on a deck, turns nobody and starts no jump; one made for the deck does; and one
/// made for the deck moves nobody on the ground.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_made_for_another_place_moves_nobody() {
    let (_h, mut a, mut p, mut c, [_, p_char_id, c_char_id], _vid) =
        airship_with_a_passenger(["dekmisfa", "dekmisfp", "dekmisfc"]).await;
    let mut pseq: u32 = 1;
    // A first Move for the deck, so there is a facing to keep.
    p.send_move_facing(pseq, ZERO, 0.5);
    pseq += 1;
    p.pump_for(Duration::from_millis(200)).await;
    let (_, stood, faced) = deck_place_now(&mut p, p_char_id).await;
    assert!((faced - 0.5).abs() < 1e-4, "facing on the deck: {faced}");
    beat(&mut [&mut a, &mut c]);
    for frame in [MoveFrame::World, MoveFrame::Seat] {
        for tick in 0..10 {
            p.send_move_made_for(frame, pseq, FORWARD, 2.0, tick == 4);
            pseq += 1;
            tick_one(&mut p.client, &mut p.transport);
            p.drain_positions();
            next_tick().await;
        }
        let (_, now, yaw) = deck_place_now(&mut p, p_char_id).await;
        assert!(
            near(now, stood.x, stood.y, stood.z, 1e-5) && (yaw - faced).abs() < 1e-5,
            "a Move made for {frame:?} moved them from {stood:?} to {now:?}, facing {yaw}"
        );
        beat(&mut [&mut a, &mut c]);
    }
    steer(&mut p, &mut pseq, FORWARD, 6).await;
    let (_, now, _) = deck_place_now(&mut p, p_char_id).await;
    assert!(
        stood.z - now.z > 1.0,
        "the deck's own: {stood:?} to {now:?}"
    );

    // On the ground, a Move made for a deck.
    let before = own_position_now(&mut c, c_char_id).await;
    for cseq in 1..=10 {
        c.send_move_made_for(MoveFrame::Deck, cseq, FORWARD, 0.0, false);
        tick_one(&mut c.client, &mut c.transport);
        c.drain_positions();
        next_tick().await;
    }
    let after = own_position_now(&mut c, c_char_id).await;
    assert!(
        (after.x - before.x).abs() < 1e-4 && (after.z - before.z).abs() < 1e-4,
        "a deck's Move moved someone on the ground: {before:?} to {after:?}"
    );
}

/// Aboard: a seat is taken from beside it and got up out of, a body sits down and camps on
/// the deck, a jump comes down where it began however the ship climbs, nothing is dropped,
/// and nobody gets off in the air; landed, they go down the gangway nearest them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seats_are_taken_from_beside_them_and_a_gangway_is_the_way_off() {
    let (_h, mut a, mut p, mut c, [_, p_char_id, _], vid) =
        airship_with_a_passenger(["dekseata", "dekseatp", "dekseatc"]).await;
    let (mut aseq, mut pseq) = (1u32, 1u32);

    // The port bench's seat is across the deck and forward; nothing free is beside the
    // gangway.
    p.pump_for(Duration::from_millis(600)).await;
    for (seat, line) in [
        (1u8, "That seat is too far away."),
        (ANY_SEAT, "There is no free seat beside you."),
        (0, "That seat is taken."),
        (9, "There is no such seat."),
    ] {
        p.send_board(vid, seat);
        let msgs = until_says(&mut p, line).await;
        assert!(
            says(&msgs, line) && aboard_of(&msgs, p_char_id).is_empty(),
            "seat {seat}: {msgs:?}"
        );
        beat(&mut [&mut a, &mut c]);
    }
    // Beside the starboard bench: into its nearest seat, which is told; and up again,
    // standing on it.
    walk_under_way((&mut p, &mut pseq), FORWARD, (&mut a, &mut aseq), ZERO, 17).await;
    beat(&mut [&mut c]);
    p.send_board(vid, ANY_SEAT);
    let msgs = collect_system(&mut p, Duration::from_millis(700)).await;
    assert_eq!(
        aboard_of(&msgs, p_char_id),
        vec![(Some(vid), 2)],
        "the starboard bench: {msgs:?}"
    );
    p.send_board(vid, ON_DECK);
    let msgs = collect_system(&mut p, Duration::from_millis(700)).await;
    let (_, up) = on_deck_at(&msgs, p_char_id).unwrap_or_else(|| panic!("got up: {msgs:?}"));
    assert!(near(up, 1.8, 2.05, -2.45, 1e-3), "on the bench: {up:?}");

    // Under way: a jump goes up and comes down on the same spot of the deck.
    beat(&mut [&mut c]);
    a.send_move(aseq, UP);
    aseq += 1;
    p.send_move_jump(pseq, ZERO, true);
    pseq += 1;
    let mut high = up.y;
    for _ in 0..24 {
        a.send_move(aseq, UP);
        aseq += 1;
        p.send_move(pseq, ZERO);
        pseq += 1;
        tick_one(&mut a.client, &mut a.transport);
        tick_one(&mut p.client, &mut p.transport);
        a.drain_positions();
        while let Some(bytes) = p.client.receive_message(CHANNEL_POSITION) {
            if let Ok((ServerWorldMsg::PassengerPosition { id, deck_pos, .. }, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                if id == p_char_id as u64 {
                    high = high.max(deck_pos.y);
                }
            }
        }
        next_tick().await;
    }
    a.send_move(aseq, ZERO);
    aseq += 1;
    pump_both_for(&mut a, &mut p, Duration::from_millis(200)).await;
    assert!(
        (high - up.y - 1.225).abs() < 0.06,
        "a jump's height over the deck: {high} from {}",
        up.y
    );
    let (_, down, _) = deck_place_now(&mut p, p_char_id).await;
    assert!(
        near(down, up.x, up.y, up.z, 1e-3),
        "down where it began: {up:?} to {down:?}"
    );
    let (high, _) = vehicle_position_now(&mut a, vid).await;
    assert!(high.y > GROUND + 8.0, "well up: {high:?}");

    // Sat down on the deck, a camp begins; a step ends both. Nothing is dropped, and there
    // is no getting off up here.
    beat(&mut [&mut a, &mut c]);
    p.send_sit();
    p.send_camp();
    let msgs = collect_system(&mut p, Duration::from_millis(500)).await;
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::CampUpdate { active: true, .. })),
        "a camp on a deck: {msgs:?}"
    );
    p.send_move(pseq, AFT);
    pseq += 1;
    let msgs = collect_system(&mut p, Duration::from_millis(500)).await;
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::CampUpdate { active: false, .. })),
        "a step ends it: {msgs:?}"
    );
    beat(&mut [&mut a, &mut c]);
    p.send_drop_item("base", 0, 1);
    let msgs = until_says(&mut p, "You cannot do that while aboard.").await;
    assert!(
        says(&msgs, "You cannot do that while aboard.")
            && !msgs
                .iter()
                .any(|m| matches!(m, ServerWorldMsg::InventoryDelta { .. })),
        "the loaf stays: {msgs:?}"
    );
    beat(&mut [&mut a, &mut c]);
    p.pump_for(Duration::from_millis(1_500)).await;
    p.send_disembark();
    let msgs = until_says(&mut p, TOO_HIGH).await;
    assert!(
        says(&msgs, TOO_HIGH) && teleports(&msgs).is_empty(),
        "still aboard: {msgs:?}"
    );

    // Down, and off: put at the foot of the starboard gangway, the nearer.
    beat(&mut [&mut c]);
    steer(&mut a, &mut aseq, DOWN, 40).await;
    let (landed, yaw) = vehicle_position_now(&mut a, vid).await;
    assert!(
        (landed.y - GROUND).abs() < 0.05 && yaw.abs() < 1e-3,
        "down again: {landed:?} facing {yaw}"
    );
    beat(&mut [&mut c]);
    p.send_disembark();
    let (msgs, c_msgs) = tokio::join!(
        until_says(&mut p, "You step down."),
        collect_system(&mut c, Duration::from_millis(1_000)),
    );
    let put = teleports(&msgs);
    assert!(
        put.len() == 1
            && (put[0].x - landed.x - FOOT.0).abs() < 0.05
            && (put[0].z - landed.z - FOOT.1).abs() < 0.05
            && (put[0].y - GROUND).abs() < 0.05,
        "at the gangway's foot: {put:?}, the ship at {landed:?}"
    );
    assert_eq!(aboard_of(&msgs, p_char_id), vec![(None, 0)]);
    // (The player on the ground has been told every place they took since.)
    assert_eq!(
        aboard_of(&c_msgs, p_char_id),
        vec![(Some(vid), 2), (Some(vid), ON_DECK), (None, 0)]
    );
    pseq += 10;
    steer(
        &mut p,
        &mut pseq,
        Vec3 {
            x: 1.0,
            y: 0.0,
            z: 0.0,
        },
        8,
    )
    .await;
    let here = own_position_now(&mut p, p_char_id).await;
    assert!(
        here.x - put[0].x > 1.0 && (here.y - GROUND).abs() < 0.05,
        "on foot again: {put:?} to {here:?}"
    );
}

/// Someone who arrives while a passenger is about the deck is shown the ship, the body,
/// then where on the deck it stands and faces; and when the owner leaves in the air the
/// passenger is set down on the ground under the ship, unhurt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newcomer_is_shown_who_is_on_the_deck_and_its_end_sets_them_down() {
    let (h, mut a, mut p, mut c, [_, p_char_id, _], vid) =
        airship_with_a_passenger(["deknewa", "deknewp", "deknewc"]).await;
    let (mut aseq, mut pseq) = (1u32, 1u32);
    walk_under_way((&mut p, &mut pseq), FORWARD, (&mut a, &mut aseq), UP, 12).await;
    p.send_move_facing(pseq, ZERO, PI / 2.0);
    p.pump_for(Duration::from_millis(200)).await;
    let (_, stood, _) = deck_place_now(&mut p, p_char_id).await;

    let arrives = async {
        let (n_session, n_char_id, _) =
            provision_client(&h.auth_url, "deknewn", "Lateo", "Human", "Warrior").await;
        set_char_pos(&h.db_url, n_char_id, BERTH.0 - 12.0, BERTH.1).await;
        let n_token = request_world_token(&h.auth_url, &n_session, n_char_id).await;
        WorldClient::start(n_token, &n_session, n_char_id).await
    };
    let mut n = kept_up(&mut [&mut a, &mut p, &mut c], arrives).await;
    let mut aboard = [&mut a, &mut p, &mut c];
    let (msgs, ()) = tokio::join!(
        collect_system(&mut n, Duration::from_millis(1_000)),
        pump_all_for(&mut aboard, Duration::from_millis(1_000)),
    );
    let who = p_char_id as u64;
    let ship_at = msgs
        .iter()
        .position(|m| matches!(m, ServerWorldMsg::VehicleSpawn { id, .. } if *id == vid));
    let body_at = msgs
        .iter()
        .position(|m| matches!(m, ServerWorldMsg::EntitySpawn { id, .. } if *id == who));
    let place_at = msgs.iter().position(|m| {
        matches!(m, ServerWorldMsg::PlayerAboard { id, vehicle: Some(v), seat: ON_DECK, .. }
            if *id == who && *v == vid)
    });
    assert!(
        ship_at.is_some() && ship_at < body_at && body_at < place_at,
        "the ship, the body, the place, in that order: {msgs:?}"
    );
    let told = msgs.iter().find_map(|m| match m {
        ServerWorldMsg::PlayerAboard {
            id,
            deck_pos,
            deck_yaw,
            ..
        } if *id == who => Some((*deck_pos, *deck_yaw)),
        _ => None,
    });
    let (place, faced) = told.expect("told above");
    assert!(
        near(place, stood.x, stood.y, stood.z, 1e-4) && (faced - PI / 2.0).abs() < 1e-3,
        "where they stand now, not where they came aboard: {place:?} facing {faced}, not \
         {stood:?}"
    );

    // The owner quits up here.
    beat(&mut [&mut p, &mut c, &mut n]);
    let (up, _) = vehicle_position_now(&mut a, vid).await;
    assert!(up.y > GROUND + 5.0, "in the air: {up:?}");
    a.send_disconnect();
    let (msgs, ()) = tokio::join!(
        until_says(&mut p, "The Airship's owner has left"),
        a.pump_for(Duration::from_millis(300)),
    );
    let put = teleports(&msgs);
    assert!(
        put.len() == 1 && (put[0].y - GROUND).abs() < 0.05,
        "set down on the ground: {msgs:?}"
    );
    assert!(
        despawned(&msgs, vid) && !says(&msgs, "You hit the ground hard"),
        "the ship is gone and nobody is hurt: {msgs:?}"
    );
    assert_eq!(aboard_of(&msgs, p_char_id), vec![(None, 0)]);
}
