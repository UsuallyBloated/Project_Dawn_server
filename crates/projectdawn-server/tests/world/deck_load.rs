//! A full airship with real clients aboard (the client repo's docs/design/vehicles.md,
//! section 4): twelve of them, each over its own socket, first standing together on the
//! ground and then under way, one at the helm, five walking about the deck and six standing
//! on it. What each is told, how evenly it arrives, and how long the server's ticks take.
//! The same sums without the sockets, for fifty aboard, are `world/tick/vehicles/cost.rs`'s.
//!
//! A minute long and only worth reading from a release build, so it is run by hand:
//!   cargo test --release -p projectdawn-server --test world deck_load -- --ignored --nocapture

use crate::common::*;
use protocol::world::ANY_SEAT;
use std::collections::HashMap;

const BELL: &str = "res://data/loot/items/airship_bell.tres";
/// As many as the airship may carry (data/vehicles.toml).
const CREW: usize = 12;
const WALKERS: usize = 5;
const BERTH: (f32, f32) = (0.0, 80.0);
/// How long they stand on the ground, and how long they sail.
const ASHORE: Duration = Duration::from_secs(10);
const SAILING: Duration = Duration::from_secs(40);
/// How often each client reads its socket: the finest a gap is seen.
const LOOK: Duration = Duration::from_millis(5);

/// What one client heard on the position channel: for each stream, by its kind and whose
/// it is, how many messages and the longest wait between two of them.
#[derive(Default)]
struct Heard {
    streams: HashMap<(&'static str, u64), Stream>,
}

struct Stream {
    count: u32,
    last: Instant,
    gap: Duration,
}

impl Heard {
    fn note(&mut self, msg: &ServerWorldMsg, now: Instant) {
        let key = match msg {
            ServerWorldMsg::Position { id, .. } => ("ground", *id),
            ServerWorldMsg::VehiclePosition { id, .. } => ("ship", *id),
            ServerWorldMsg::PassengerPosition { id, .. } => ("deck", *id),
            _ => return,
        };
        let s = self.streams.entry(key).or_insert(Stream {
            count: 0,
            last: now,
            gap: Duration::ZERO,
        });
        s.count += 1;
        s.gap = s.gap.max(now - s.last);
        s.last = now;
    }

    fn total(&self) -> u32 {
        self.streams.values().map(|s| s.count).sum()
    }

    fn of(&self, kind: &'static str, id: u64) -> (u32, Duration) {
        self.streams
            .get(&(kind, id))
            .map_or((0, Duration::MAX), |s| (s.count, s.gap))
    }

    fn any_of(&self, kind: &'static str) -> bool {
        self.streams.keys().any(|(k, _)| *k == kind)
    }
}

/// One of the crew: their client, the sequence of their next Move, and what each Move
/// asks for, by the Move's number.
struct Hand {
    client: WorldClient,
    id: u64,
    seq: u32,
}

/// Every client on its own socket for `length`, a Move each server tick from `steer`
/// (who, Move number) -> (direction, facing, jump). What each heard comes back.
async fn all_aboard(
    crew: &mut [Hand],
    length: Duration,
    steer: impl Fn(usize, u32) -> (Vec3, f32, bool),
) -> Vec<Heard> {
    let mut heard: Vec<Heard> = crew.iter().map(|_| Heard::default()).collect();
    let started = Instant::now();
    let (mut last, mut moves) = (started, 0u32);
    while started.elapsed() < length {
        tokio::time::sleep(LOOK).await;
        let now = Instant::now();
        let since = now - last;
        last = now;
        let due = started.elapsed() >= TICK_DT * moves;
        for (who, hand) in crew.iter_mut().enumerate() {
            let c = &mut hand.client;
            if due {
                let (dir, yaw, jump) = steer(who, moves);
                c.send_move_made_for(c.frame, hand.seq, dir, yaw, jump);
                hand.seq += 1;
                if moves.is_multiple_of(40) {
                    c.send_heartbeat();
                }
            }
            c.client.update(since);
            c.transport
                .update(since, &mut c.client)
                .expect("a client's socket");
            c.transport
                .send_packets(&mut c.client)
                .expect("a client's socket");
            for channel in [CHANNEL_SYSTEM, CHANNEL_POSITION] {
                while let Some(bytes) = c.client.receive_message(channel) {
                    if let Ok((msg, _)) = bincode::serde::decode_from_slice::<ServerWorldMsg, _>(
                        &bytes,
                        bincode_cfg(),
                    ) {
                        c.note(&msg);
                        heard[who].note(&msg, now);
                    }
                }
            }
        }
        if due {
            moves += 1;
        }
    }
    heard
}

/// (median, 99th percentile, worst) of the ticks from `from` on, in ms, and how many
/// seconds after the server's start the worst was: at sixty it is the checkpoint, which
/// saves everyone in the one tick (`world health` times it by itself).
fn times(all: &[u32], from: usize) -> (f64, f64, f64, f64) {
    let mut us = all[from..].to_vec();
    us.sort_unstable();
    let at =
        |share: f64| f64::from(us[((us.len() as f64 * share) as usize).min(us.len() - 1)]) / 1000.0;
    let worst = (from..all.len()).max_by_key(|&i| all[i]).unwrap_or(from);
    (at(0.5), at(0.99), at(1.0), worst as f64 / 20.0)
}

/// The crew's accounts and characters, straight into the database (the auth service lets
/// five a minute register from one address), each logged in and standing at the foot of the
/// gangway; the first holds the bell.
async fn muster(h: &Harness) -> Vec<Hand> {
    let pool = db::open(&h.db_url).await.expect("open pool");
    let mut crew = Vec::new();
    for n in 0..CREW {
        let letter = (b'a' + n as u8) as char;
        let username = format!("shiphand{letter}");
        let account = db::create_account(&pool, &username, "hunter2!", None)
            .await
            .expect("an account");
        let char_id =
            db::create_character(&pool, account, &format!("Hand{letter}"), "Human", "Warrior")
                .await
                .expect("a character");
        strip_starter_kit(&h.db_url, char_id).await;
        set_char_pos(
            &h.db_url,
            char_id,
            if n == 0 { BERTH.0 } else { BERTH.0 + 4.3 },
            BERTH.1 + 3.0,
        )
        .await;
        if n == 0 {
            give_char_item(&h.db_url, char_id, "base", 0, BELL, 1).await;
        }
        let (mut ws, _) = tokio_tungstenite::connect_async(&h.auth_url)
            .await
            .expect("auth ws connect");
        let resp = rpc(
            &mut ws,
            serde_json::json!({
                "type": "Login",
                "username": username,
                "password": "hunter2!",
                "client_version": "0.1.0",
            }),
        )
        .await;
        assert_eq!(resp["type"], "LoginOk", "login {username}: {resp}");
        let session = resp["session_token"]
            .as_str()
            .expect("a session")
            .to_string();
        let token = request_world_token(&h.auth_url, &session, char_id).await;
        let client = WorldClient::start(token, &session, char_id).await;
        crew.push(Hand {
            client,
            id: char_id as u64,
            seq: 1,
        });
        // (Everyone already in goes on answering the server.)
        all_aboard(&mut crew, Duration::from_millis(100), |_, _| {
            (ZERO, 0.0, false)
        })
        .await;
    }
    crew
}

const ZERO: Vec3 = Vec3 {
    x: 0.0,
    y: 0.0,
    z: 0.0,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a minute long, and only a release build's times mean anything; run by hand"]
async fn a_full_airship_for_a_minute() {
    let (h, ticks) = start_timed().await;
    let mut crew = muster(&h).await;

    // Ashore: everyone's position to everyone, every tick.
    let so_far = || ticks.lock().expect("the times").len();
    let from = so_far();
    let ashore = all_aboard(&mut crew, ASHORE, |_, _| (ZERO, 0.0, false)).await;
    let ground_times = times(&ticks.lock().expect("the times"), from);

    // She is rung for, and the crew goes aboard.
    crew[0].client.send_use_consumable_base(0);
    let calm = |_: usize, _: u32| (ZERO, 0.0, false);
    let shown = all_aboard(&mut crew, Duration::from_secs(1), calm).await;
    let vid = shown[1]
        .streams
        .keys()
        .find(|(kind, _)| *kind == "ship")
        .expect("the airship is in view")
        .1;
    for hand in crew.iter_mut().skip(1) {
        hand.client.send_board(vid, ANY_SEAT);
    }
    all_aboard(&mut crew, Duration::from_secs(3), calm).await;
    assert_eq!(
        crew[0].client.frame,
        MoveFrame::Seat,
        "the owner has the helm"
    );
    assert!(
        crew[1..].iter().all(|c| c.client.frame == MoveFrame::Deck),
        "everyone else is on the deck"
    );

    // Under way: up for three seconds, then round in wide turns, the walkers going up and
    // down the starboard side, turning about and jumping now and then.
    let steer = |who: usize, n: u32| -> (Vec3, f32, bool) {
        if who == 0 {
            let heading = n as f32 * 0.01;
            let up = if n < 60 { 0.8 } else { 0.0 };
            return (
                Vec3 {
                    x: -heading.sin() * 0.6,
                    y: up,
                    z: -heading.cos() * 0.6,
                },
                heading,
                false,
            );
        }
        if who > WALKERS {
            return (ZERO, 0.0, false);
        }
        // Up and down, a little out of step with one another.
        let forward = ((n + who as u32 * 5) / 14).is_multiple_of(2);
        let z = if forward { -1.0 } else { 1.0 };
        let facing = if forward { 0.0 } else { std::f32::consts::PI };
        (
            Vec3 { x: 0.0, y: 0.0, z },
            facing,
            (n + who as u32 * 7).is_multiple_of(60),
        )
    };
    // (The first second is not counted: everyone sets off.)
    all_aboard(&mut crew, Duration::from_secs(1), steer).await;
    let from = so_far();
    let aboard = all_aboard(&mut crew, SAILING, steer).await;
    let ticked = so_far() - from;
    let ship_times = times(&ticks.lock().expect("the times"), from);

    let secs = |d: Duration| d.as_secs_f64();
    let rate = |heard: &[Heard], over: Duration| -> f64 {
        heard.iter().map(|h| f64::from(h.total())).sum::<f64>() / secs(over) / 20.0
    };
    println!(
        "{CREW} real clients ashore: {:.0} messages a tick, ticks of {:.2} ms (median) {:.2} ms \
         (p99) {:.2} ms (worst)",
        rate(&ashore, ASHORE),
        ground_times.0,
        ground_times.1,
        ground_times.2
    );
    println!(
        "aboard, {WALKERS} walking: {:.0} messages a tick, ticks of {:.2} ms (median) {:.2} ms \
         (p99) {:.2} ms (worst, {:.1} s after the start) over {ticked} ticks",
        rate(&aboard, SAILING),
        ship_times.0,
        ship_times.1,
        ship_times.2,
        ship_times.3
    );

    // Every client hears where the ship is every tick, and whoever is on her deck where
    // they are; whoever walks is heard of by everyone as often; nobody aboard has a
    // position on the ground; and no stream stops.
    let due = secs(SAILING) * 20.0;
    let most = Duration::from_millis(250);
    let (mut longest, mut quietest) = (Duration::ZERO, f64::INFINITY);
    for (who, heard) in aboard.iter().enumerate() {
        let mut every_tick = vec![("ship", vid)];
        if who > 0 {
            every_tick.push(("deck", crew[who].id));
        }
        for (kind, id) in every_tick {
            let (count, gap) = heard.of(kind, id);
            longest = longest.max(gap);
            quietest = quietest.min(f64::from(count) / due);
            assert!(
                f64::from(count) > due * 0.95 && gap < most,
                "client {who} heard {kind} {id} {count} times of {due:.0}, with a gap of {gap:?}"
            );
        }
        for (other, hand) in crew.iter().enumerate().skip(1) {
            if other == who {
                continue;
            }
            let (count, gap) = heard.of("deck", hand.id);
            // (A walker turning about at the end of the side stands for a moment.)
            let least = if other <= WALKERS {
                due * 0.6
            } else {
                due * 0.09
            };
            assert!(
                f64::from(count) > least && gap < Duration::from_millis(900),
                "client {who} heard of {other} on the deck {count} times, with a gap of {gap:?}"
            );
        }
        assert!(
            !heard.any_of("ground"),
            "nobody aboard has a position on the ground"
        );
    }
    println!(
        "the ship's stream and one's own: {:.1}% of the ticks at the least, the longest gap {longest:?}",
        quietest * 100.0
    );
    assert!(
        rate(&aboard, SAILING) < rate(&ashore, ASHORE),
        "a crew under way costs less than a crowd ashore"
    );
}
