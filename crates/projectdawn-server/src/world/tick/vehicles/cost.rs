//! What a crowded ship costs the server (the client repo's
//! docs/design/vehicles.md, section 4). An airship under way over the zone as it
//! is shipped, with people in her seats, standing on her deck and walking about on
//! it, all of them watching one another: how long the vehicle step and the relay
//! take a tick, and what every client aboard is sent, read off the messages that
//! reach it. Beside it, what the same people cost standing together on the ground,
//! where everyone's position goes to everyone every tick.
//!
//! What is sent is held in every build. The times are held in a release build
//! alone, and shown by
//!   cargo test --release -p projectdawn-server --lib vehicles::cost -- --nocapture

use super::*;
use crate::world::connection::tests::test_spawn;
use crate::world::{
    connection_config, items, obstacles, terrain, CHANNEL_POSITION, CHANNEL_SYSTEM, TICK_DT,
};
use rand::{Rng, SeedableRng};
use std::sync::Arc;

/// The time a tick's vehicle step and relay may take together at the 99th
/// percentile with fifty aboard, of the tick's fifty milliseconds.
const BUDGET_MS: f64 = 2.0;
/// The ticks before the counting starts: everyone is told who is aboard.
const SETTLING: u32 = 40;

/// What a run of the scene came to.
struct Cost {
    aboard: usize,
    walking: usize,
    ticks: u32,
    step_us: Vec<u32>,
    relay_us: Vec<u32>,
    /// Messages on the position channel that reached a client, and their bytes.
    messages: u64,
    bytes: u64,
    /// How far she flew and how far everyone walked on her, m.
    flown: f32,
    walked: f32,
    /// How many of the walkers' ticks took them anywhere (one held by a rail or
    /// a crate stands).
    moves: u64,
}

impl Cost {
    fn percentile(sorted: &[u32], share: f64) -> f64 {
        let at = ((sorted.len() as f64 * share).ceil() as usize).clamp(1, sorted.len());
        f64::from(sorted[at - 1]) / 1000.0
    }

    /// The step and the relay together, a tick, at the 99th percentile, ms.
    fn both_p99(&self) -> f64 {
        let mut both: Vec<u32> = self
            .step_us
            .iter()
            .zip(&self.relay_us)
            .map(|(a, b)| a + b)
            .collect();
        both.sort_unstable();
        Self::percentile(&both, 0.99)
    }

    fn sent_a_tick(&self) -> f64 {
        self.messages as f64 / f64::from(self.ticks)
    }

    /// What the relay should send a tick: the ship's own position to everyone
    /// aboard; of everyone on her deck, whoever moved to everyone aboard and
    /// whoever stood to themself and, once a keepalive, to the rest; nothing for
    /// anyone in a seat.
    fn expected_a_tick(&self, standing: usize) -> f64 {
        let n = self.aboard as f64;
        let moving = self.moves as f64 / f64::from(self.ticks);
        let still = (standing + self.walking) as f64 - moving;
        let keepalive = TICK_DT.as_secs_f64() / rules::VEHICLE_KEEPALIVE.as_secs_f64();
        n + moving * n + still * (1.0 + (n - 1.0) * keepalive)
    }

    fn tell(&self) {
        let sorted = |v: &[u32]| {
            let mut v = v.to_vec();
            v.sort_unstable();
            v
        };
        let (step, relay) = (sorted(&self.step_us), sorted(&self.relay_us));
        let ground = (self.aboard * self.aboard) as f64;
        println!(
            "airship, {} aboard, {} walking, {} ticks ({:.0} m flown, {:.0} m walked): \
             step {:.3} ms (median) {:.3} ms (p99), relay {:.3} ms {:.3} ms, both {:.3} ms (p99); \
             sent a tick {:.0} messages, {:.1} KB (standing on the ground: {:.0} messages)",
            self.aboard,
            self.walking,
            self.ticks,
            self.flown,
            self.walked,
            Self::percentile(&step, 0.5),
            Self::percentile(&step, 0.99),
            Self::percentile(&relay, 0.5),
            Self::percentile(&relay, 0.99),
            self.both_p99(),
            self.sent_a_tick(),
            self.bytes as f64 / f64::from(self.ticks) / 1024.0,
            ground,
        );
    }
}

/// `seated` in her seats (one at the helm), `standing` and `walking` on her deck,
/// whatever her capacity says: she flies in wide turns over the zone for `ticks`
/// ticks while the walkers wander, turn and jump at random.
fn under_way(seated: usize, standing: usize, walking: usize, ticks: u32) -> Cost {
    let mut rng = rand::rngs::StdRng::seed_from_u64(7);
    let terrain = terrain::compiled()
        .clone()
        .with_obstacles(Arc::clone(obstacles::compiled()));
    let kind = rules::kind("airship").expect("the airship ships");
    let deck = kind.deck.as_ref().expect("with a deck");
    let bell = items::lookup("res://data/loot/items/airship_bell.tres").expect("her deed");
    let started = Instant::now();
    let mut server = renet::RenetServer::new(connection_config());
    let mut aoi = AoiGrid::default();
    let mut enemies = HashMap::new();
    let mut vehicles = HashMap::new();
    let mut connections = HashMap::new();
    let mut clients = Vec::new();
    // Over the open ground, high enough to pass over everything on it.
    let start = terrain.ground_vec(Vec3f {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    });
    let aboard = seated + standing + walking;
    let everyone: Vec<ClientId> = (1..=aboard as ClientId).collect();
    for &cid in &everyone {
        let mut spawn = test_spawn();
        spawn.char_id = cid as i64;
        spawn.account_id = cid as i64;
        spawn.name = format!("Crew{cid}");
        let mut conn = PerConnection::from_spawn(spawn, started);
        conn.ready = true;
        conn.in_world = true;
        conn.teleport_to(start);
        conn.aoi_cell = aoi::cell_for(start.x, start.z);
        aoi.insert(cid as EntityId, conn.aoi_cell);
        connections.insert(cid, conn);
        clients.push((cid, server.new_local_client(cid)));
    }
    let owner = everyone[0];
    if let Some(conn) = connections.get_mut(&owner) {
        conn.inventory
            .add_item(bell.path.as_str(), 1)
            .expect("room for the deed");
    }
    let mut ship = Vehicle {
        id: rules::mint_vehicle_id(),
        kind,
        owner,
        deed: bell.path.as_str(),
        pose: Pose {
            pos: Vec3f {
                y: start.y + 60.0,
                ..start
            },
            yaw: 0.0,
        },
        seats: vec![None; kind.seats.len()],
        walkers: Vec::new(),
        set_down: start,
        sequence: 0,
        driver_ack: 0,
        speed_now: 0.0,
        flown: true,
        empty_since: None,
        cell: aoi::cell_for(start.x, start.z),
        last_sent_at: None,
    };
    let vid = ship.id;
    for (n, &cid) in everyone.iter().enumerate() {
        let place = if n < seated {
            Place::Seat(n as u8)
        } else {
            let p = loop {
                let p = P2::new(rng.gen_range(-2.3..2.3), rng.gen_range(-7.5..7.5));
                if deck.room_at(p, deck.floor) {
                    break p;
                }
            };
            Place::Deck(OnDeck {
                pos: Vec3f {
                    x: p.x,
                    y: deck.floor,
                    z: p.z,
                },
                yaw: rng.gen_range(-3.0..3.0),
                vertical: fall::Vertical::default(),
            })
        };
        take_place(
            &mut server,
            &mut connections,
            &everyone,
            cid,
            &mut ship,
            place,
            started,
        );
    }
    vehicles.insert(vid, ship);

    let mut cost = Cost {
        aboard,
        walking,
        ticks,
        step_us: Vec::new(),
        relay_us: Vec::new(),
        messages: 0,
        bytes: 0,
        flown: 0.0,
        walked: 0.0,
        moves: 0,
    };
    let walkers = &everyone[aboard - walking..];
    for tick in 0..SETTLING + ticks {
        let now = started + TICK_DT * tick;
        // Everyone's last Move is a tick old; the helm turns her slowly.
        for (cid, conn) in &mut connections {
            conn.last_move_received = Some(now);
            conn.last_move_seq = tick + 1;
            if *cid == owner {
                conn.latest_direction = Vec3f {
                    x: -(tick as f32 * 0.004).sin(),
                    y: 0.0,
                    z: -(tick as f32 * 0.004).cos(),
                };
                conn.yaw = tick as f32 * 0.004;
            }
        }
        for cid in walkers {
            if let Some(conn) = connections.get_mut(cid) {
                if rng.gen_ratio(1, 15) {
                    let a: f32 = rng.gen_range(-3.2..3.2);
                    conn.latest_direction = Vec3f {
                        x: a.sin(),
                        y: 0.0,
                        z: a.cos(),
                    };
                }
                conn.jump_wanted = rng.gen_ratio(1, 40);
            }
        }
        let was = vehicles[&vid].pose.pos;
        let stood: Vec<Vec3f> = walkers
            .iter()
            .map(|c| place_on_deck(&connections, *c))
            .collect();
        let mut parts = VehicleParts {
            server: &mut server,
            connections: &mut connections,
            enemies: &mut enemies,
            vehicles: &mut vehicles,
            aoi: &aoi,
            terrain: &terrain,
        };
        let t0 = Instant::now();
        step_vehicles(&mut parts, now, TICK_DT.as_secs_f32(), &everyone);
        let step = t0.elapsed();
        // (The movement step files everyone under the ship's cell.)
        for (cid, conn) in &mut connections {
            let p = conn.aoi_pos();
            let cell = aoi::cell_for(p.x, p.z);
            aoi.update(*cid as EntityId, conn.aoi_cell, cell);
            conn.aoi_cell = cell;
        }
        let mut parts = VehicleParts {
            server: &mut server,
            connections: &mut connections,
            enemies: &mut enemies,
            vehicles: &mut vehicles,
            aoi: &aoi,
            terrain: &terrain,
        };
        let t1 = Instant::now();
        relay_vehicles(&mut parts, now, &everyone);
        let relay = t1.elapsed();
        server.update(TICK_DT);
        let counting = tick >= SETTLING;
        for (cid, client) in &mut clients {
            client.update(TICK_DT);
            server
                .process_local_client(*cid, client)
                .expect("a client that is connected");
            while client.receive_message(CHANNEL_SYSTEM).is_some() {}
            while let Some(bytes) = client.receive_message(CHANNEL_POSITION) {
                if counting {
                    cost.messages += 1;
                    cost.bytes += bytes.len() as u64;
                }
            }
        }
        if counting {
            cost.step_us.push(step.as_micros() as u32);
            cost.relay_us.push(relay.as_micros() as u32);
            cost.flown += was.distance_to(vehicles[&vid].pose.pos);
            for (cid, from) in walkers.iter().zip(stood) {
                let went = from.distance_to(place_on_deck(&connections, *cid));
                cost.walked += went;
                cost.moves += u64::from(went > DECK_MOVED);
            }
        }
    }
    let ship = &vehicles[&vid];
    assert_eq!(
        (ship.seats.iter().flatten().count(), ship.walkers.len()),
        (seated, standing + walking),
        "everyone is aboard to the end"
    );
    assert!(
        cost.flown > 0.8 * kind.speed * ticks as f32 * TICK_DT.as_secs_f32(),
        "she was under way ({:.0} m)",
        cost.flown
    );
    assert!(
        cost.walked > 0.5 * walking as f32 * ticks as f32 * TICK_DT.as_secs_f32(),
        "the walkers walked ({:.0} m)",
        cost.walked
    );
    cost
}

fn place_on_deck(connections: &HashMap<ClientId, PerConnection>, cid: ClientId) -> Vec3f {
    connections[&cid]
        .aboard
        .as_ref()
        .and_then(Aboard::on_deck)
        .expect("a walker is on the deck")
        .pos
}

#[test]
fn a_crowded_ship_costs_little_and_sends_less_than_a_crowd_on_the_ground() {
    // (A debug build is ten times as slow and is not timed.)
    let timed = !cfg!(debug_assertions);
    let ticks = if timed { 1200 } else { 300 };
    // Fifty aboard, twenty of them walking: far more than she may carry. Then
    // the most she may.
    for (seated, standing, walking) in [(9, 21, 20), (4, 3, 5)] {
        let cost = under_way(seated, standing, walking, ticks);
        cost.tell();
        let expected = cost.expected_a_tick(standing);
        assert!(
            (cost.sent_a_tick() - expected).abs() < expected * 0.05,
            "sent {:.0} messages a tick where {expected:.0} are due",
            cost.sent_a_tick()
        );
        let ground = (cost.aboard * cost.aboard) as f64;
        assert!(
            cost.sent_a_tick() < ground * 0.7,
            "sent {:.0} a tick; a crowd on the ground sends {ground:.0}",
            cost.sent_a_tick()
        );
        if timed {
            assert!(
                cost.both_p99() < BUDGET_MS,
                "the step and the relay took {:.3} ms at the 99th percentile",
                cost.both_p99()
            );
        }
    }
}
