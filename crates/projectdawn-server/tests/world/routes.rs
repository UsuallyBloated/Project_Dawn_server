//! Chasing by route (the client repo's docs/design/mob_navigation.md, section 4),
//! with a real client: a creature its own walk does not get to whoever it is after
//! asks the route map for a way and walks it, every step its own, held all the way.

use crate::common::*;
use projectdawn_server::world::obstacles::{Obstacles, Prism};

const Z: f32 = 100.0;
/// The fence's east end.
const END: f32 = 20.0;

/// A fence a metre high along the row z = 100, sixty metres long: a body sees
/// and casts over it, and nothing walks onto it (a creature steps up half a
/// metre and never jumps).
fn fence() -> Obstacles {
    Obstacles::from_prisms(&[Prism::rect(-40.0, Z - 0.2, END, Z + 0.2, 0.0, 1.0)])
        .expect("valid test obstacles")
}

/// A gnoll across a long fence from somebody it has seen. Its own walk follows
/// the fence toward the nearer end, twenty metres off, and at its pace gives up
/// before it is there (eight seconds, rule C5): on the server before routes it
/// went home, healed, saw them again and set off again, for good. With the map
/// it asks for a way, walks it round the end and arrives. It is held all the
/// way round (a Smite at it then is refused: it is evading), and once it has
/// come and struck, it is struck.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creature_comes_round_a_long_fence_by_its_route() {
    let h =
        start_with_obstacles_and_routes(fence(), (-45.0, Z - 12.0), (END + 6.0, Z + 12.0)).await;
    // A dev spawn lands 3 m in front of the GM (yaw 0 faces -z): the Cleric a
    // pace and a half one side of the fence, the gnoll as far the other.
    let (mut a, a_id) = gm_at(&h, "fenced", "Cleric", 20, 0.0, Z + 1.5).await;
    let me = a_id as u64;
    let still = Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    a.send_move_facing(1, still, 0.0);
    a.pump_for(Duration::from_millis(200)).await;
    a.send_dev_spawn("Gnoll Raider", 1, 100_000.0, 1, 2.0, 30.0);
    let spawn = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == "Gnoll Raider")
        })
        .await;
    let Some(ServerWorldMsg::EnemySpawn {
        id: gnoll,
        pos: home,
        ..
    }) = spawn
    else {
        panic!("the gnoll spawns");
    };
    assert!(
        home.z < Z - 1.0 && home.x.abs() < 1.0,
        "across the fence: {home:?}"
    );

    // Smite it once it has been on its way a while, and again once it has
    // come and struck.
    let on_the_way = Duration::from_secs(6);
    let start = Instant::now();
    let mut beat = start;
    let mut positions: Vec<Vec3> = Vec::new();
    let mut heard: Vec<(Duration, ServerWorldMsg)> = Vec::new();
    let (mut first, mut second) = (false, None);
    let mut struck_me: Option<Duration> = None;
    while start.elapsed() < Duration::from_secs(50) {
        let t = start.elapsed();
        if !first && t >= on_the_way {
            first = true;
            a.send_cast_spell("Smite", Some(gnoll));
        }
        if let (Some(came), None) = (struck_me, second) {
            if t >= came + Duration::from_millis(600) && t >= on_the_way + Duration::from_secs(3) {
                second = Some(t);
                a.send_cast_spell("Smite", Some(gnoll));
            }
        }
        if second.is_some_and(|sent| t >= sent + Duration::from_secs(2)) {
            break;
        }
        if beat.elapsed() >= Duration::from_secs(2) {
            a.send_heartbeat();
            beat = Instant::now();
        }
        tick_one(&mut a.client, &mut a.transport);
        while let Some(bytes) = a.client.receive_message(CHANNEL_POSITION) {
            if let Ok((ServerWorldMsg::Position { id, pos, .. }, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                if id == gnoll {
                    positions.push(pos);
                }
            }
        }
        while let Some(bytes) = a.client.receive_message(CHANNEL_SYSTEM) {
            if let Ok((msg, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                let at_me = matches!(&msg,
                    ServerWorldMsg::Hit { attacker, target, .. } | ServerWorldMsg::Miss { attacker, target }
                        if *attacker == gnoll && *target == me);
                if at_me {
                    struck_me.get_or_insert(t);
                }
                heard.push((t, msg));
            }
        }
        next_tick().await;
    }

    let east = positions.iter().map(|p| p.x).fold(f32::MIN, f32::max);
    let said: Vec<String> = heard
        .iter()
        .filter_map(|(t, m)| match m {
            ServerWorldMsg::CastFail { reason, .. } => {
                Some(format!("{:.1}s {reason}", t.as_secs_f32()))
            }
            _ => None,
        })
        .collect();
    let came = struck_me.unwrap_or_else(|| {
        panic!(
            "the gnoll comes round the fence and strikes (it went east to x = {east:.1}; last seen {:?})",
            positions.last()
        )
    });
    assert!(east > END + 0.3, "round the fence's end: east to {east}");
    // How near the fence its middle ever came: a body is 0.4 m round.
    let nearest = positions
        .iter()
        .map(|p| {
            let dx = p.x - p.x.clamp(-40.0, END);
            let dz = p.z - p.z.clamp(Z - 0.2, Z + 0.2);
            dx.hypot(dz)
        })
        .fold(f32::MAX, f32::min);
    assert!(
        nearest > 0.39,
        "never through the fence or over it: its middle came within {nearest:.2} m of it"
    );
    assert!(
        heard.iter().any(|(t, m)| *t < came
            && matches!(m, ServerWorldMsg::CastFail { reason, .. } if reason == "Your target is evading.")),
        "on its way round it is held: the Smite at it is refused (refusals: {said:?})"
    );
    assert!(
        !heard.iter().any(|(t, m)| *t < came
            && matches!(m, ServerWorldMsg::Hit { attacker, target, .. } if *attacker == me && *target == gnoll)),
        "and nothing lands on it before it has come"
    );
    assert!(
        heard.iter().any(|(t, m)| *t > came
            && matches!(m, ServerWorldMsg::Hit { attacker, target, .. } if *attacker == me && *target == gnoll)),
        "once it has come and struck, it is struck (refusals: {said:?})"
    );
}

/// The counting house's study, over Thalia's bank (`rooms.rs` enters the world
/// there).
const STUDY: (f32, f32, f32) = (-843.38, 7.07, 768.63);

/// What a client saw as it went: where the server last put it, where a creature
/// went, and what it was told, each with when.
struct Seen {
    me: u64,
    creature: u64,
    began: Instant,
    beat: Instant,
    own: Vec3,
    /// How often the server has said where the walker is: once in each of its
    /// ticks.
    words: u32,
    creature_at: Vec<(Duration, Vec3)>,
    heard: Vec<(Duration, ServerWorldMsg)>,
}

impl Seen {
    /// One tick of the client: what it sent goes out, what came in is kept.
    async fn tick(&mut self, c: &mut WorldClient) {
        self.look(c, world::TICK_DT);
        next_tick().await;
    }

    /// Until the server's next word on where the walker is. What is sent
    /// straight after it is carried out in the very next of the server's ticks,
    /// and the word after that says what came of it.
    async fn word(&mut self, c: &mut WorldClient) {
        let (before, since) = (self.words, Duration::from_millis(2));
        for _ in 0..500 {
            self.look(c, since);
            if self.words > before {
                return;
            }
            tokio::time::sleep(since).await;
        }
        panic!("no word from the server in a second");
    }

    fn look(&mut self, c: &mut WorldClient, since: Duration) {
        if self.beat.elapsed() >= Duration::from_secs(2) {
            c.send_heartbeat();
            self.beat = Instant::now();
        }
        look(&mut c.client, &mut c.transport, since);
        let t = self.began.elapsed();
        while let Some(bytes) = c.client.receive_message(CHANNEL_POSITION) {
            if let Ok((ServerWorldMsg::Position { id, pos, .. }, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                if id == self.me {
                    self.own = pos;
                    self.words += 1;
                } else if id == self.creature {
                    self.creature_at.push((t, pos));
                }
            }
        }
        while let Some(bytes) = c.client.receive_message(CHANNEL_SYSTEM) {
            if let Ok((msg, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                self.heard.push((t, msg));
            }
        }
    }

    /// Whether a door stands open, by the last word on it (every door is shut
    /// when a world starts).
    fn open(&self, door: u16) -> bool {
        self.heard
            .iter()
            .rev()
            .find_map(|(_, m)| match m {
                ServerWorldMsg::DoorState { door: d, open } if *d == door => Some(*open),
                _ => None,
            })
            .unwrap_or(false)
    }

    fn lines(&self) -> Vec<String> {
        let msgs: Vec<ServerWorldMsg> = self.heard.iter().map(|(_, m)| m.clone()).collect();
        system_lines(&msgs)
    }
}

/// Walk to (x, z) on the server's own word and stop there: a Move for each of
/// its ticks, aimed from where it last put the walker and no longer than what
/// is left, and a halt once it is there. In step with the server and not with a
/// clock of the client's own: as the two fell, a Move was carried out for one
/// tick, for two or for none, and the walker went to and fro and was twice as
/// long on the way.
async fn walk_to(c: &mut WorldClient, seq: &mut u32, seen: &mut Seen, x: f32, z: f32) {
    let step = world::RUN_SPEED * 0.05;
    let still = Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    for _ in 0..400 {
        let (dx, dz) = (x - seen.own.x, z - seen.own.z);
        let dist = dx.hypot(dz);
        if dist <= 0.08 {
            return;
        }
        let scale = (dist / step).min(1.0) / dist;
        c.send_move(
            *seq,
            Vec3 {
                x: dx * scale,
                y: 0.0,
                z: dz * scale,
            },
        );
        *seq += 1;
        seen.word(c).await;
        if dist <= step {
            // The last of it: halted, and looked at again.
            c.send_move(*seq, still);
            *seq += 1;
            seen.word(c).await;
        }
    }
    panic!(
        "the walk to ({x:.2}, {z:.2}) stops at {:?} (told: {:?})",
        seen.own,
        seen.lines()
    );
}

/// In the town itself, on the zone's own map: somebody on the quay with a gnoll
/// behind them goes into the counting house, up its stair and into the study
/// over the bank, and shuts the study's door. The gnoll comes after: through
/// the house, up the stair, to the door, which it opens, and in. Before routes
/// no creature climbed a stair after anybody (its own walk goes straight at
/// them and along a wall), so upstairs was where a chase ended: it stood below,
/// evading, gave up and went home.
///
/// The way the walker takes is the map's own: asked for as a creature asks,
/// from where a new character arrives to the study, and walked from the last
/// place before its first door.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gnoll_follows_into_a_house_up_its_stair_and_through_a_shut_door() {
    use projectdawn_server::world::routes::{file, search, NO_DOOR};
    use projectdawn_server::world::{obstacles, terrain, STARTER_SPAWN};

    let ground = terrain::compiled()
        .clone()
        .with_obstacles(Arc::new((**obstacles::compiled()).clone()));
    let routes = file::for_ground(&ground).expect("the zone's map");
    let mut study = STARTER_SPAWN;
    (study.x, study.y, study.z) = STUDY;
    let ask = search::Ask {
        from: STARTER_SPAWN,
        to: study,
        reach: 0.4,
        leash: 400.0,
        opens_doors: true,
    };
    let (found, _) = search::find_within(&routes, &ground, &ask, 400_000);
    let route = found.expect("a way from the market to the study");
    let way: Vec<(Vec3, Vec<u16>)> = route
        .corners
        .iter()
        .map(|c| {
            let p = search::pos_of(&routes, &ground, *c).expect("a place of the map");
            let doors = routes.block(c.block).expect("a block").doors;
            (
                Vec3 {
                    x: p.x,
                    y: p.y,
                    z: p.z,
                },
                doors.iter().copied().filter(|d| *d != NO_DOOR).collect(),
            )
        })
        .collect();
    let mut doors: Vec<u16> = way.iter().flat_map(|(_, d)| d.iter().copied()).collect();
    doors.dedup();
    let first = way
        .iter()
        .position(|(_, d)| !d.is_empty())
        .expect("a door on the way");
    let (from, end) = (way[first - 1].0, way[way.len() - 1].0);
    let study_door = *doors.last().expect("a door");
    assert!(
        doors.len() >= 2 && end.y - from.y > 3.0 && (end.x - STUDY.0).hypot(end.z - STUDY.2) < 0.4,
        "the way leads through two doors and up a floor to the study: doors {doors:?}, from {from:?} to {end:?}"
    );
    // A dev spawn lands 3 m in front of the GM: it looks back along the way it
    // would have come, so the gnoll stands behind it on the quay.
    let behind = way[..first - 1]
        .iter()
        .rev()
        .map(|(p, _)| *p)
        .find(|p| (p.x - from.x).hypot(p.z - from.z) >= 3.0)
        .expect("the way comes along the quay");
    let yaw = (from.x - behind.x).atan2(from.z - behind.z);

    let h = start_in_the_town().await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "followed", "Followed", "Human", "Warrior").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "followed", true)
        .await
        .expect("set is_gm");
    set_char_level(&h.db_url, char_id, 20).await;
    seed_position(&h.db_url, char_id, from.x, from.z).await;
    seed_height(&h.db_url, char_id, from.y).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    a.pump_for(Duration::from_millis(300)).await;
    let stood = own_position_now(&mut a, char_id).await;
    assert!(
        (stood.x - from.x).hypot(stood.z - from.z) < 0.3 && (stood.y - from.y).abs() < 0.1,
        "enters the world before the counting house's door: {stood:?}, asked for {from:?}"
    );
    let me = char_id as u64;
    let mut seq: u32 = 1;
    let still = Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    a.send_move_facing(seq, still, yaw);
    seq += 1;
    a.pump_for(Duration::from_millis(200)).await;
    // (A slow one, a metre a second: the walker is in the study with the door
    // shut long before it, however the machine is loaded.)
    a.send_dev_spawn("Gnoll Raider", 1, 100_000.0, 1, 1.0, 30.0);
    let spawn = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == "Gnoll Raider")
        })
        .await;
    let Some(ServerWorldMsg::EnemySpawn {
        id: gnoll,
        pos: gnoll_home,
        ..
    }) = spawn
    else {
        panic!("the gnoll spawns");
    };
    assert!(
        (gnoll_home.y - from.y).abs() < 0.3,
        "on the quay behind them: {gnoll_home:?}"
    );

    // In, up and into the study, opening each door on the way.
    let mut seen = Seen {
        me,
        creature: gnoll,
        began: Instant::now(),
        beat: Instant::now(),
        own: stood,
        words: 0,
        creature_at: Vec::new(),
        heard: Vec::new(),
    };
    for (p, named) in &way[first..] {
        for door in named {
            if !seen.open(*door) {
                a.send_use_door(*door, true);
                let asked = Instant::now();
                while !seen.open(*door) {
                    assert!(
                        asked.elapsed() < Duration::from_secs(3),
                        "door {door} opens for the walker at {:?} (told: {:?})",
                        seen.own,
                        seen.lines()
                    );
                    seen.tick(&mut a).await;
                }
            }
        }
        walk_to(&mut a, &mut seq, &mut seen, p.x, p.z).await;
    }
    assert!(
        (seen.own.y - STUDY.1).abs() < 0.1,
        "in the study: {:?}",
        seen.own
    );
    // The study's door shut behind them: by their hand, or by itself.
    let asked = Instant::now();
    let mut sent = false;
    while seen.open(study_door) {
        if !sent && asked.elapsed() >= Duration::from_millis(1200) {
            sent = true;
            a.send_use_door(study_door, false);
        }
        assert!(
            asked.elapsed() < Duration::from_secs(13),
            "the study's door shuts (the gnoll last at {:?}; told: {:?})",
            seen.creature_at.last(),
            seen.lines()
        );
        seen.tick(&mut a).await;
    }
    let shut = seen.began.elapsed();
    let below = seen.creature_at.last().map(|(_, p)| *p);
    assert!(
        below.is_none_or(|p| p.y < STUDY.1 - 0.5 || (p.x - seen.own.x).hypot(p.z - seen.own.z) > 3.0),
        "the gnoll is still on its way when the door shuts: {below:?}"
    );

    // And the gnoll comes.
    let by_the_gnoll = |m: &ServerWorldMsg| {
        matches!(m,
            ServerWorldMsg::Hit { attacker, target, .. } | ServerWorldMsg::Miss { attacker, target }
                if *attacker == gnoll && *target == me)
    };
    let waited = Instant::now();
    let mut struck: Option<Duration> = None;
    while struck.is_none() && waited.elapsed() < Duration::from_secs(90) {
        seen.tick(&mut a).await;
        struck = seen
            .heard
            .iter()
            .find(|(t, m)| *t > shut && by_the_gnoll(m))
            .map(|(t, _)| *t);
    }
    let last = seen.creature_at.last().map(|(_, p)| *p);
    let highest = seen
        .creature_at
        .iter()
        .map(|(_, p)| p.y)
        .fold(f32::MIN, f32::max);
    let Some(struck) = struck else {
        panic!(
            "the gnoll comes up to the study and strikes: it was last at {last:?}, got as high as {highest:.2}, and the study's door is {} (told: {:?})",
            if seen.open(study_door) { "open" } else { "shut" },
            seen.lines()
        );
    };
    assert!(
        seen.heard.iter().any(|(t, m)| *t > shut
            && *t <= struck
            && matches!(m, ServerWorldMsg::DoorState { door, open: true } if *door == study_door)),
        "it opened the study's door, which was shut on it"
    );
    assert!(
        seen.creature_at
            .iter()
            .any(|(_, p)| p.y > from.y + 1.0 && p.y < STUDY.1 - 1.0),
        "it came up by the stair"
    );
    let at = last.expect("seen");
    assert!(
        (at.y - STUDY.1).abs() < 0.3 && (at.x - seen.own.x).hypot(at.z - seen.own.z) < 2.6,
        "and stands in the study beside them: {at:?}, they at {:?}",
        seen.own
    );
}
