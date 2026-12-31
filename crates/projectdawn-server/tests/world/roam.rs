//! Wandering wildlife (docs/design/wandering_wildlife.md): animals that live in a region
//! instead of at a spawn point. Each test runs a small roam table of its own on an 800 m
//! flat plate (`start_with_roamers`): the town clearance is 150 m, so the regions sit
//! 330 m south of the town, 290 m from the nearest camp spawn. Every other harness runs
//! with roaming off. Every test here fails on the server before wandering wildlife, which
//! had no roam table and never moved an idle mob.

use crate::common::*;
use projectdawn_server::world::terrain::Terrain;
use std::collections::HashMap;

/// The middle of every test region.
const REGION: Vec3 = Vec3 {
    x: 0.0,
    y: 0.0,
    z: 330.0,
};

/// As long as a test waits for what must happen, on however busy a machine.
const LONG: Duration = Duration::from_secs(20);

/// Wide enough to hold Coldrun, where the roam map's walk begins (`roam::SETTLEMENTS`).
fn plate() -> Terrain {
    Terrain::flat(100, 20.0, 0.0)
}

fn flat_dist(a: Vec3, b: Vec3) -> f32 {
    ((a.x - b.x).powi(2) + (a.z - b.z).powi(2)).sqrt()
}

/// A character of `class` in the world at (x, z), on a GM account when `gm`.
async fn enter_at(
    h: &Harness,
    user: &str,
    class: &str,
    gm: bool,
    x: f32,
    z: f32,
) -> (WorldClient, i64) {
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, user, &format!("{user}a"), "Human", class).await;
    if gm {
        let pool = db::open(&h.db_url).await.expect("open pool");
        db::set_account_gm(&pool, user, true)
            .await
            .expect("set is_gm");
    }
    seed_position(&h.db_url, char_id, x, z).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    (WorldClient::start(token, &session, char_id).await, char_id)
}

/// Pump for `d`, keeping every system message and the newest position of every body.
async fn watch(
    c: &mut WorldClient,
    d: Duration,
    at: &mut HashMap<u64, Vec3>,
) -> Vec<ServerWorldMsg> {
    let end = Instant::now() + d;
    let mut next_beat = Instant::now();
    let mut out = Vec::new();
    while Instant::now() < end {
        if Instant::now() >= next_beat {
            c.send_heartbeat();
            next_beat = Instant::now() + Duration::from_secs(2);
        }
        tick_one(&mut c.client, &mut c.transport);
        drain(c, at, &mut out);
        next_tick().await;
    }
    out
}

/// Pump until `done` says so of everything heard since the call, or for `most` at the
/// longest; what was heard. (For what a test waits FOR: a busy machine makes it slow, not
/// wrong. What must NOT happen is then watched for a fixed while after.)
async fn watch_until(
    c: &mut WorldClient,
    most: Duration,
    at: &mut HashMap<u64, Vec3>,
    done: impl Fn(&[ServerWorldMsg]) -> bool,
) -> Vec<ServerWorldMsg> {
    let end = Instant::now() + most;
    let mut next_beat = Instant::now();
    let mut out = Vec::new();
    while Instant::now() < end && !done(&out) {
        if Instant::now() >= next_beat {
            c.send_heartbeat();
            next_beat = Instant::now() + Duration::from_secs(2);
        }
        tick_one(&mut c.client, &mut c.transport);
        drain(c, at, &mut out);
        next_tick().await;
    }
    out
}

fn drain(c: &mut WorldClient, at: &mut HashMap<u64, Vec3>, out: &mut Vec<ServerWorldMsg>) {
    while let Some(bytes) = c.client.receive_message(CHANNEL_POSITION) {
        if let Ok((ServerWorldMsg::Position { id, pos, .. }, _)) =
            bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
        {
            at.insert(id, pos);
        }
    }
    while let Some(bytes) = c.client.receive_message(CHANNEL_SYSTEM) {
        if let Ok((msg, _)) =
            bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
        {
            out.push(msg);
        }
    }
}

/// The wanderers named `name` among these messages: (id, where it appeared).
fn spawns_named(msgs: &[ServerWorldMsg], name: &str) -> Vec<(u64, Vec3)> {
    msgs.iter()
        .filter_map(|m| match m {
            ServerWorldMsg::EnemySpawn {
                id, mob_name, pos, ..
            } if mob_name == name => Some((*id, *pos)),
            _ => None,
        })
        .collect()
}

/// Whether a line beginning `prefix` was said among these messages.
fn said(msgs: &[ServerWorldMsg], prefix: &str) -> bool {
    msgs.iter()
        .any(|m| matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text.starts_with(prefix)))
}

fn targeted(msgs: &[ServerWorldMsg], mob: u64, who: i64) -> bool {
    msgs.iter().any(|m| {
        matches!(m, ServerWorldMsg::EntityTarget { id, target: Some(t) }
            if *id == mob && *t == who as u64)
    })
}

/// A wanderer walks on its own: a watcher standing in view, beyond its aggro radius, sees
/// it leave the spot it appeared at and keep to its region, and it never targets anyone.
/// (Positions go only to players who can see the mob, so the watcher is what makes the
/// walk observable; the mob AI itself runs only while someone is in the world.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wanderer_walks_its_region_on_its_own() {
    let h = start_with_roamers(
        plate(),
        r#"
        [[roam]]
        desc = "a quick rat in a 60 m circle"
        mob = { name = "Roam Rat", level = 1, hp = 20.0, dmg = 1, speed = 5.0, aggro = 5.0 }
        region = { center = [0.0, 330.0], radius = 60.0 }
        count = 1
        respawn = 600.0
        "#,
    )
    .await;
    // 20 m from the nearest point of the region: in view, out of its 5 m aggro. (The
    // region is 60 m, not 30: a leg is 20 to 80 m, and `pick_leg` gives up after eight
    // draws that land outside the region, which in a 30 m circle happened often enough
    // that the rat then stood its 5 to 25 s pause through the whole watch; the audit of
    // 2026-11-17 saw it fail alone once in five runs, at 0.0 m.)
    let (mut c, _me) = enter_at(&h, "watcher", "Warrior", false, 0.0, 250.0).await;
    let mut at = HashMap::new();
    let seeded = watch(&mut c, Duration::from_millis(1_500), &mut at).await;
    let rats = spawns_named(&seeded, "Roam Rat");
    assert_eq!(
        rats.len(),
        1,
        "the one slot's rat is in the world: {seeded:?}"
    );
    let (rat, born) = rats[0];
    assert!(
        flat_dist(born, REGION) <= 60.0,
        "it appeared in its region, at {born:?}"
    );

    // An amble of 2 m/s (5.0 x 0.4): a leg is at least 20 m, so 5 m takes about 3 s once
    // it sets off. The watch ends as soon as it has, and otherwise runs long enough to
    // cover one failed leg draw and its longest pause (25 s) with room to walk after.
    let mut furthest = 0.0_f32;
    let mut msgs = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(40);
    while Instant::now() < deadline && furthest < 5.0 {
        msgs.extend(watch(&mut c, Duration::from_millis(250), &mut at).await);
        if let Some(pos) = at.get(&rat) {
            furthest = furthest.max(flat_dist(*pos, born));
            assert!(
                flat_dist(*pos, REGION) <= 60.5,
                "it left its region: {pos:?}"
            );
        }
    }
    assert!(
        furthest >= 5.0,
        "a wanderer walks; this one got {furthest:.1} m from where it appeared"
    );
    assert!(
        !msgs.iter().any(
            |m| matches!(m, ServerWorldMsg::EntityTarget { id, target: Some(_) } if *id == rat)
        ),
        "nobody came within its aggro radius, so it targets nobody"
    );
}

/// A wanderer's fight begins where it stands, and that is where it walks back to: it
/// notices a player on its way (its idle scan runs as it walks), the player takes off (a
/// GM's flight makes every mob forget them), and the wolf goes home to the spot where the
/// fight began and heals there, not to the spot it first appeared at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wanderer_goes_home_to_where_its_fight_began() {
    let h = start_with_roamers(
        plate(),
        r#"
        [[roam]]
        desc = "one wolf in a 60 m circle"
        mob = { name = "Roam Wolf", level = 1, hp = 500.0, dmg = 1, speed = 3.0, aggro = 12.0 }
        region = { center = [0.0, 330.0], radius = 60.0 }
        count = 1
        respawn = 600.0
        "#,
    )
    .await;
    // 15 m outside the region's nearest edge (the region is 60 m: a 30 m one made the 20 to 80 m
    // legs fail their draws and the wolf stand still for the pauses between): past the wolf's
    // 12 m aggro wherever it is.
    let (mut c, me) = enter_at(&h, "puller", "Warrior", true, 0.0, 255.0).await;
    let mut at = HashMap::new();
    let seeded = watch(&mut c, Duration::from_millis(1_500), &mut at).await;
    let (wolf, born) = *spawns_named(&seeded, "Roam Wolf")
        .first()
        .expect("the wolf is in the world");

    // Let it walk well away from where it appeared (its first leg is at least 20 m).
    let deadline = Instant::now() + Duration::from_secs(40);
    while at.get(&wolf).is_none_or(|p| flat_dist(*p, born) < 15.0) {
        assert!(Instant::now() < deadline, "the wolf never walked 15 m");
        let _ = watch(&mut c, Duration::from_millis(200), &mut at).await;
    }

    // Walk at it until it turns on us.
    let mut seq: u32 = 1;
    let mut msgs = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !targeted(&msgs, wolf, me) {
        assert!(
            Instant::now() < deadline,
            "the wolf never noticed the player"
        );
        let (own, its) = (at.get(&(me as u64)).copied(), at.get(&wolf).copied());
        if let (Some(own), Some(its)) = (own, its) {
            let d = flat_dist(own, its).max(0.01);
            c.send_move(
                seq,
                Vec3 {
                    x: (its.x - own.x) / d,
                    y: 0.0,
                    z: (its.z - own.z) / d,
                },
            );
            seq += 1;
        }
        tick_one(&mut c.client, &mut c.transport);
        drain(&mut c, &mut at, &mut msgs);
        next_tick().await;
    }
    let began = at[&wolf];
    assert!(
        flat_dist(began, born) >= 4.0,
        "the fight began {:.1} m from where the wolf appeared; the test needs them apart",
        flat_dist(began, born)
    );
    // Stand, let it close, then take off: the wolf forgets us and walks home.
    c.send_move(
        seq,
        Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
    );
    let _ = watch(&mut c, Duration::from_millis(1_500), &mut at).await;
    c.send_gm_command("fly 25");
    let mut healed_at = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    while healed_at.is_none() {
        assert!(Instant::now() < deadline, "the wolf never reached its home");
        let msgs = watch(&mut c, Duration::from_millis(100), &mut at).await;
        // A mob that reaches home heals to full, and that is told to everyone.
        if msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::HealthUpdate { id, .. } if *id == wolf))
        {
            healed_at = at.get(&wolf).copied();
        }
    }
    let home = healed_at.expect("the wolf's position at its heal");
    assert!(
        flat_dist(home, began) <= 2.5,
        "it went home to {home:?}, {:.1} m from where the fight began ({began:?})",
        flat_dist(home, began)
    );
    assert!(
        flat_dist(home, born) >= 1.5,
        "it went back to where it first appeared, not to where the fight began"
    );
}

/// A respawn never lands near a player: a GM standing in the middle of a 70 m region
/// clears it six times, and each time the rat comes back in the ring past
/// `ROAM_POP_CLEARANCE` (60 m), never beside them. (Only a quarter of the region is that
/// far out, so six respawns by chance alone would land near the GM all but once in a
/// few thousand runs.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_respawn_never_lands_beside_a_player() {
    let h = start_with_roamers(
        plate(),
        r#"
        [[roam]]
        desc = "a rat that comes back in two seconds"
        mob = { name = "Roam Rat", level = 1, hp = 20.0, dmg = 1, speed = 2.0, aggro = 3.0 }
        region = { center = [0.0, 330.0], radius = 70.0 }
        count = 1
        respawn = 2.0
        "#,
    )
    .await;
    let (mut c, _me) = enter_at(&h, "camper", "Warrior", true, REGION.x, REGION.z).await;
    let mut at = HashMap::new();
    let seeded = watch(&mut c, Duration::from_millis(1_500), &mut at).await;
    assert_eq!(spawns_named(&seeded, "Roam Rat").len(), 1);

    for round in 0..6 {
        c.send_dev_despawn_enemies();
        let mut back = None;
        let deadline = Instant::now() + Duration::from_secs(8);
        while back.is_none() {
            assert!(
                Instant::now() < deadline,
                "round {round}: the rat never came back"
            );
            let msgs = watch(&mut c, Duration::from_millis(200), &mut at).await;
            back = spawns_named(&msgs, "Roam Rat").first().copied();
        }
        let (_, pos) = back.expect("a respawn");
        let d = flat_dist(pos, REGION);
        assert!(
            d >= world::roam::ROAM_POP_CLEARANCE - 0.5,
            "round {round}: it came back {d:.1} m from the player"
        );
        assert!(d <= 70.5, "round {round}: outside its region, {d:.1} m out");
    }
}

/// A pack fights together. Two passive wolves (they never start a fight, so nothing but
/// the pack rule can bring the second in): a Cleric smites one from range, it turns on
/// the caster, and its packmate, which nobody touched, takes the same target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_packmate_joins_its_packmates_fight() {
    let h = start_with_roamers(
        plate(),
        // A region too small for a leg (8 m across, a leg is 20 m at least), so the
        // pair stands where it appeared.
        r#"
        [[roam]]
        desc = "a passive pair"
        mob = { name = "Roam Wolf", level = 1, hp = 5000.0, dmg = 1, speed = 3.0, aggro = 0.0, leash = 35.0 }
        region = { center = [0.0, 330.0], radius = 4.0 }
        count = 1
        pack = 2
        respawn = 600.0
        "#,
    )
    .await;
    // 14 to 22 m from anywhere the pair can be: inside Smite's 30 m and both leashes.
    let (mut c, me) = enter_at(&h, "smiter", "Cleric", false, 0.0, 312.0).await;
    let mut at = HashMap::new();
    let seeded = watch(&mut c, Duration::from_millis(1_500), &mut at).await;
    let pack = spawns_named(&seeded, "Roam Wolf");
    assert_eq!(pack.len(), 2, "a pack of two: {seeded:?}");
    assert!(
        flat_dist(pack[0].1, pack[1].1) <= world::roam::PACK_SPREAD + 0.5,
        "the pack appears together"
    );
    // Passive: standing 14 m off for two seconds provokes nothing.
    let quiet = watch(&mut c, Duration::from_secs(2), &mut at).await;
    assert!(
        !targeted(&quiet, pack[0].0, me) && !targeted(&quiet, pack[1].0, me),
        "a passive animal starts no fight"
    );

    c.send_cast_spell("Smite", Some(pack[0].0));
    let msgs = watch(&mut c, Duration::from_secs(2), &mut at).await;
    assert!(
        targeted(&msgs, pack[0].0, me),
        "the smitten wolf turns on the caster: {msgs:?}"
    );
    assert!(
        targeted(&msgs, pack[1].0, me),
        "its packmate, untouched, joins the fight"
    );
    // And it comes: both wolves close on the caster (3 m/s over 22 m at most). A
    // passive animal nobody touched would stand where it was.
    let own = at
        .get(&(me as u64))
        .copied()
        .expect("the caster's own position");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let near = |id: u64| at.get(&id).is_some_and(|p| flat_dist(*p, own) <= 3.0);
        if near(pack[0].0) && near(pack[1].0) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "both wolves reach the caster; they are at {:?} and {:?}",
            at.get(&pack[0].0),
            at.get(&pack[1].0)
        );
        let _ = watch(&mut c, Duration::from_millis(200), &mut at).await;
    }
}

/// Whoever a pack has merely come for is on no list of a packmate they never touched,
/// as with a camp's helper (`whoever_a_camp_came_for_answers_for_no_kill_they_had_no_part_in`).
/// Two passive wolves: A smites one, and its packmate comes for A as well. B, standing by,
/// kills the packmate. B answers for that in standing; A is told of none at all. (A pack's
/// join wrote a token of hate until 2026-12-30: A paid as B did, and while B kept the wolf
/// busy A was hunted by it, so refused every vehicle.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whoever_a_pack_came_for_answers_for_no_wolf_they_never_touched() {
    let h = start_with_roamers(
        plate(),
        // Three or more of A's level 1 Smites to a wolf, so A's one kills neither.
        r#"
        [[roam]]
        desc = "a passive pair"
        mob = { name = "Roam Wolf", level = 1, hp = 25.0, dmg = 0, speed = 3.0, aggro = 0.0, leash = 35.0, faction = "wildlife" }
        region = { center = [0.0, 330.0], radius = 4.0 }
        count = 1
        pack = 2
        respawn = 600.0
        "#,
    )
    .await;
    let (b_session, b_id, _stale) =
        provision_client(&h.auth_url, "packkiller", "packkillera", "Human", "Cleric").await;
    set_char_level(&h.db_url, b_id, 20).await;
    seed_position(&h.db_url, b_id, 6.0, 312.0).await;
    let b_token = request_world_token(&h.auth_url, &b_session, b_id).await;
    let mut b = WorldClient::start(b_token, &b_session, b_id).await;
    let (mut a, a_id) = enter_at(&h, "packpuller", "Cleric", false, 0.0, 312.0).await;
    let (mut a_at, mut b_at) = (HashMap::new(), HashMap::new());
    let seeded = watch_until(&mut a, LONG, &mut a_at, |m| {
        spawns_named(m, "Roam Wolf").len() == 2
    })
    .await;
    let pack = spawns_named(&seeded, "Roam Wolf");
    assert_eq!(pack.len(), 2, "a pack of two: {seeded:?}");
    let (struck, packmate) = (pack[0].0, pack[1].0);

    a.send_cast_spell("Smite", Some(struck));
    let msgs = watch_until(&mut a, LONG, &mut a_at, |m| {
        targeted(m, struck, a_id) && targeted(m, packmate, a_id)
    })
    .await;
    assert!(
        targeted(&msgs, packmate, a_id),
        "its packmate comes for A too: {msgs:?}"
    );

    // B kills the packmate, a Smite at a time (3 s apart). A does nothing more.
    let died = |msgs: &[ServerWorldMsg]| {
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::EntityDied { id } if *id == packmate))
    };
    let standing = |msgs: &[ServerWorldMsg]| {
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::FactionUpdate { .. }))
    };
    let (mut a_heard, mut b_heard) = (Vec::new(), Vec::new());
    for _ in 0..8 {
        b.send_cast_spell("Smite", Some(packmate));
        let wait = Duration::from_millis(3_200);
        let (from_a, from_b) = tokio::join!(
            watch(&mut a, wait, &mut a_at),
            watch(&mut b, wait, &mut b_at)
        );
        a_heard.extend(from_a);
        b_heard.extend(from_b);
        if died(&b_heard) {
            break;
        }
    }
    assert!(died(&b_heard), "B kills the packmate: {b_heard:?}");
    assert!(
        standing(&b_heard),
        "B answers for it in standing: {b_heard:?}"
    );
    assert!(died(&a_heard), "A saw it die: {a_heard:?}");
    assert!(
        !standing(&a_heard),
        "A, whom it had only come for, answers for nothing: {a_heard:?}"
    );
}

/// A pack that sets on one body does not fight from one spot (entity/spread.rs). Four
/// wolves come down one line at a caster; within a few seconds they stand a pace apart
/// round them, every one of them still within reach and still biting. Before creatures
/// made room for one another, a pack came to rest in one heap and fought from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pack_on_one_target_stands_round_it() {
    let h = start_with_roamers(
        plate(),
        r#"
        [[roam]]
        desc = "a hungry pack"
        mob = { name = "Roam Wolf", level = 1, hp = 5000.0, dmg = 1, speed = 3.0, aggro = 30.0, leash = 40.0 }
        region = { center = [0.0, 330.0], radius = 4.0 }
        count = 1
        pack = 4
        respawn = 600.0
        "#,
    )
    .await;
    // Level 30 and whole: four wolves bite for a point each, for half a minute.
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "ringed", "ringeda", "Human", "Cleric").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    sqlx::query("UPDATE characters SET level = 30, hp = 99999.0 WHERE id = ?1")
        .bind(char_id)
        .execute(&pool)
        .await
        .expect("level the character");
    seed_position(&h.db_url, char_id, 0.0, 312.0).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;
    let me = char_id as u64;

    let mut at = HashMap::new();
    let seeded = watch(&mut c, Duration::from_millis(1_500), &mut at).await;
    let pack: Vec<u64> = spawns_named(&seeded, "Roam Wolf")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(pack.len(), 4, "a pack of four: {seeded:?}");
    // They come (22 m at the most, at 3 m/s) and sort themselves out.
    let _ = watch(&mut c, Duration::from_secs(16), &mut at).await;
    // Then a while of the fight as it stands.
    let fight = watch(&mut c, Duration::from_secs(6), &mut at).await;
    let own = at.get(&me).copied().expect("the caster's own position");
    let wolves: Vec<Vec3> = pack
        .iter()
        .map(|id| at.get(id).copied().expect("every wolf was seen"))
        .collect();
    for (id, pos) in pack.iter().zip(&wolves) {
        assert!(
            flat_dist(*pos, own) <= 1.9,
            "wolf {id} is {} m from the caster, out of its reach",
            flat_dist(*pos, own)
        );
        let bites = fight
            .iter()
            .filter(|m| {
                matches!(m, ServerWorldMsg::Hit { attacker, target, .. }
                    | ServerWorldMsg::Miss { attacker, target, .. }
                    if attacker == id && *target == me)
            })
            .count();
        assert!(bites >= 1, "wolf {id} did not strike in six seconds");
    }
    // A pace apart (`spread::SPACING_M`, 1 m), every pair of them.
    for (i, a) in wolves.iter().enumerate() {
        for b in &wolves[i + 1..] {
            assert!(
                flat_dist(*a, *b) >= 0.95,
                "two wolves stand {} m apart: {wolves:?}",
                flat_dist(*a, *b)
            );
        }
    }
}

/// Creatures that help their own kind (entity/assist.rs; the user, 2026-12-28: "humanoids
/// and intelligent creatures assist eachother ... within a particular range"). Two gnolls
/// that help from 15 m stand a few paces apart, with a bandit that helps its own kind and a
/// wolf that helps nobody beside them. One gnoll is smitten: the other, untouched, comes
/// for the caster; the bandit and the wolf stand where they are. Then the bandit is
/// smitten, and it alone turns. Before this rule nothing but a wolf pack ever joined a
/// fight it was not struck in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creature_helps_its_own_kind_and_no_other() {
    let h = start_with_roamers(
        plate(),
        // Passive (they notice nobody themselves), in regions too small for a leg, so
        // each stands where it appeared: all within 11 m of one another.
        r#"
        [[roam]]
        desc = "two gnolls that help their kind"
        mob = { name = "Kin Gnoll", level = 1, hp = 5000.0, dmg = 1, speed = 3.0, aggro = 0.0, leash = 35.0, faction = "gnoll_raiders", assist = 15.0 }
        region = { center = [0.0, 330.0], radius = 3.0 }
        count = 2
        respawn = 600.0

        [[roam]]
        desc = "a bandit, which helps bandits"
        mob = { name = "Kin Bandit", level = 1, hp = 5000.0, dmg = 1, speed = 3.0, aggro = 0.0, leash = 35.0, faction = "bandits", assist = 15.0 }
        region = { center = [5.0, 331.0], radius = 1.5 }
        count = 1
        respawn = 600.0

        [[roam]]
        desc = "a wolf, which helps nobody"
        mob = { name = "Aloof Wolf", level = 1, hp = 5000.0, dmg = 1, speed = 3.0, aggro = 0.0, leash = 35.0, faction = "wildlife" }
        region = { center = [-5.0, 331.0], radius = 1.5 }
        count = 1
        respawn = 600.0
        "#,
    )
    .await;
    // 13 to 23 m from anywhere they can be: inside Smite's 30 m and every leash. Level
    // 20, for the mana of two Smites.
    let (session, me, _stale) =
        provision_client(&h.auth_url, "kinsmiter", "kinsmitera", "Human", "Cleric").await;
    set_char_level(&h.db_url, me, 20).await;
    seed_position(&h.db_url, me, 0.0, 312.0).await;
    let token = request_world_token(&h.auth_url, &session, me).await;
    let mut c = WorldClient::start(token, &session, me).await;
    let mut at = HashMap::new();
    let seeded = watch_until(&mut c, LONG, &mut at, |m| {
        spawns_named(m, "Kin Gnoll").len() == 2
            && spawns_named(m, "Kin Bandit").len() == 1
            && spawns_named(m, "Aloof Wolf").len() == 1
    })
    .await;
    let gnolls = spawns_named(&seeded, "Kin Gnoll");
    let bandit = spawns_named(&seeded, "Kin Bandit");
    let wolf = spawns_named(&seeded, "Aloof Wolf");
    assert_eq!(gnolls.len(), 2, "two gnolls: {seeded:?}");
    assert_eq!((bandit.len(), wolf.len()), (1, 1), "a bandit and a wolf");
    let (bandit, wolf) = (bandit[0].0, wolf[0].0);
    assert!(
        flat_dist(gnolls[0].1, gnolls[1].1) <= 6.5,
        "the gnolls stand within their range of each other"
    );
    // Nobody is in a fight: nobody has anything to join.
    let quiet = watch(&mut c, Duration::from_secs(2), &mut at).await;
    for id in [gnolls[0].0, gnolls[1].0, bandit, wolf] {
        assert!(!targeted(&quiet, id, me), "nothing starts a fight: {id}");
    }

    c.send_cast_spell("Smite", Some(gnolls[0].0));
    let mut msgs = watch_until(&mut c, LONG, &mut at, |m| {
        targeted(m, gnolls[0].0, me) && targeted(m, gnolls[1].0, me)
    })
    .await;
    // And a while more, for whoever should not come.
    msgs.extend(watch(&mut c, Duration::from_secs(1), &mut at).await);
    assert!(
        targeted(&msgs, gnolls[0].0, me),
        "the smitten gnoll turns on the caster: {msgs:?}"
    );
    assert!(
        targeted(&msgs, gnolls[1].0, me),
        "its kind, untouched, comes to its help"
    );
    assert!(
        !targeted(&msgs, bandit, me),
        "a bandit does not help a gnoll"
    );
    assert!(!targeted(&msgs, wolf, me), "a wolf helps nobody");
    // And it comes: the gnoll nobody touched closes on the caster (3 m/s over 23 m at
    // most), while the bandit and the wolf stay where they stood.
    let own = at
        .get(&(me as u64))
        .copied()
        .expect("the caster's own position");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if at
            .get(&gnolls[1].0)
            .is_some_and(|p| flat_dist(*p, own) <= 3.0)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the helping gnoll reaches the caster; it is at {:?}",
            at.get(&gnolls[1].0)
        );
        let _ = watch(&mut c, Duration::from_millis(200), &mut at).await;
    }
    let far = |id: u64| at.get(&id).is_none_or(|p| flat_dist(*p, own) >= 10.0);
    assert!(
        far(bandit) && far(wolf),
        "the bandit and the wolf did not come: {:?}, {:?}",
        at.get(&bandit),
        at.get(&wolf)
    );

    // A bandit's fight is a bandit's: smitten, it turns, and no wolf joins it.
    c.send_cast_spell("Smite", Some(bandit));
    let mut msgs = watch_until(&mut c, LONG, &mut at, |m| targeted(m, bandit, me)).await;
    msgs.extend(watch(&mut c, Duration::from_secs(1), &mut at).await);
    assert!(
        targeted(&msgs, bandit, me),
        "the smitten bandit turns on the caster: {msgs:?}"
    );
    assert!(!targeted(&msgs, wolf, me), "the wolf still helps nobody");
}

/// A GM's test creatures help their kind as the camps' do: a dev spawn carries its camp's
/// range (handlers.rs, `zones::camp_mob`), so this is the zone's own table
/// through the whole wire. Two Gnoll Raiders and two Grey Wolves are spawned on one spot,
/// unable to walk (speed 0) and blind past half a metre. One gnoll is smitten: the other
/// turns on the caster, and neither wolf does. Then one wolf is smitten: it turns, and the
/// other wolf stands as it stood. (In the town, 380 m from the nearest camp.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gms_spawned_gnolls_help_each_other_and_spawned_wolves_do_not() {
    let h = start_both().await;
    let (mut c, me) = gm_at(&h, "kinspawner", "Cleric", 20, -822.0, 739.0).await;
    let mut at = HashMap::new();
    for name in ["Gnoll Raider", "Gnoll Raider", "Grey Wolf", "Grey Wolf"] {
        c.send_dev_spawn(name, 1, 5000.0, 0, 0.0, 0.5);
    }
    let mut seeded = watch_until(&mut c, LONG, &mut at, |m| {
        spawns_named(m, "Gnoll Raider").len() == 2 && spawns_named(m, "Grey Wolf").len() == 2
    })
    .await;
    // And a while more, for anything that should not notice the caster.
    seeded.extend(watch(&mut c, Duration::from_secs(1), &mut at).await);
    let gnolls = spawns_named(&seeded, "Gnoll Raider");
    let wolves = spawns_named(&seeded, "Grey Wolf");
    assert_eq!(
        (gnolls.len(), wolves.len()),
        (2, 2),
        "two gnolls and two wolves: {seeded:?}"
    );
    let all = [gnolls[0].0, gnolls[1].0, wolves[0].0, wolves[1].0];
    assert!(
        all.iter().all(|id| !targeted(&seeded, *id, me)),
        "3 m off, past their half metre, nothing notices the caster"
    );

    c.send_cast_spell("Smite", Some(gnolls[0].0));
    let mut msgs = watch_until(&mut c, LONG, &mut at, |m| {
        targeted(m, gnolls[0].0, me) && targeted(m, gnolls[1].0, me)
    })
    .await;
    msgs.extend(watch(&mut c, Duration::from_secs(1), &mut at).await);
    assert!(
        targeted(&msgs, gnolls[0].0, me),
        "the smitten gnoll turns on the caster: {msgs:?}"
    );
    assert!(
        targeted(&msgs, gnolls[1].0, me),
        "the gnoll beside it comes to its help"
    );
    assert!(
        !targeted(&msgs, wolves[0].0, me) && !targeted(&msgs, wolves[1].0, me),
        "no wolf helps a gnoll"
    );

    // (Past the three seconds between one Smite and the next.)
    let _ = watch(&mut c, Duration::from_millis(2_500), &mut at).await;
    c.send_cast_spell("Smite", Some(wolves[0].0));
    let mut msgs = watch_until(&mut c, LONG, &mut at, |m| targeted(m, wolves[0].0, me)).await;
    msgs.extend(watch(&mut c, Duration::from_secs(1), &mut at).await);
    assert!(
        targeted(&msgs, wolves[0].0, me),
        "the smitten wolf turns on the caster: {msgs:?}"
    );
    assert!(
        !targeted(&msgs, wolves[1].0, me),
        "the wolf beside it helps nobody"
    );
}

/// Somebody a creature's own scan passes over is not found through a fight either, and it
/// is the tick's own lists that say so. A gnoll sets upon a Rogue, who hides (a creature
/// that is already on them stays on them). A second gnoll then appears 3 m off, beside the
/// fight, in sight of it and blind past half a metre: it stands as it stood, while the
/// first goes on swinging. A step ends the Hide, and the second comes for the Rogue; only
/// the fight beside it can have told it, six times as far off as it sees.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_player_is_not_found_through_a_fight() {
    let h = start_both().await;
    let (mut c, me) = gm_at(&h, "kinhider", "Rogue", 20, -822.0, 739.0).await;
    let mut at = HashMap::new();
    let swings_of = |msgs: &[ServerWorldMsg], mob: u64| {
        msgs.iter()
            .filter(|m| match m {
                ServerWorldMsg::Hit {
                    attacker, target, ..
                }
                | ServerWorldMsg::Miss { attacker, target }
                | ServerWorldMsg::Evade { attacker, target } => {
                    *attacker == mob && *target == me as u64
                }
                _ => false,
            })
            .count()
    };
    // The first sees 5 m and appears 3 m off: it sets upon the Rogue.
    c.send_dev_spawn("Gnoll Raider", 1, 5000.0, 1, 3.0, 5.0);
    let seeded = watch_until(&mut c, LONG, &mut at, |m| {
        spawns_named(m, "Gnoll Raider")
            .first()
            .is_some_and(|(id, _)| targeted(m, *id, me))
    })
    .await;
    let first = spawns_named(&seeded, "Gnoll Raider");
    assert_eq!(first.len(), 1, "one gnoll: {seeded:?}");
    let first = first[0].0;
    assert!(
        targeted(&seeded, first, me),
        "it notices the Rogue beside it: {seeded:?}"
    );

    c.send_use_skill("Hide", None);
    let hidden = |msgs: &[ServerWorldMsg]| {
        msgs.iter().any(|m| {
            matches!(m, ServerWorldMsg::ChatMessage { text, .. }
                if text == "You have hidden yourself from view.")
        })
    };
    let msgs = watch_until(&mut c, LONG, &mut at, hidden).await;
    assert!(hidden(&msgs), "hidden: {msgs:?}");

    // The second sees half a metre. It is watched until the first has swung at the Rogue
    // twice more with the second standing there (a swing is 2.5 s), and a while after.
    c.send_dev_spawn("Gnoll Raider", 1, 5000.0, 1, 3.0, 0.5);
    let appeared = |msgs: &[ServerWorldMsg]| {
        msgs.iter()
            .position(|m| matches!(m, ServerWorldMsg::EnemySpawn { .. }))
    };
    let mut msgs = watch_until(&mut c, LONG, &mut at, |m| {
        appeared(m).is_some_and(|i| swings_of(&m[i..], first) >= 2)
    })
    .await;
    msgs.extend(watch(&mut c, Duration::from_secs(1), &mut at).await);
    let second: Vec<u64> = spawns_named(&msgs, "Gnoll Raider")
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| *id != first)
        .collect();
    assert_eq!(second.len(), 1, "a second gnoll: {msgs:?}");
    let second = second[0];
    assert!(
        appeared(&msgs).is_some_and(|i| swings_of(&msgs[i..], first) >= 2),
        "the first is still on the hidden Rogue: {msgs:?}"
    );
    assert!(
        !msgs.iter().any(
            |m| matches!(m, ServerWorldMsg::EntityTarget { id, target: Some(_) } if *id == second)
        ),
        "hidden, the Rogue is not found through the fight: {msgs:?}"
    );

    // A step ends the Hide: along +X, which is away from both gnolls. The position
    // channel is unreliable, so the step is sent again until it is seen to have told.
    let mut msgs = Vec::new();
    for step in 0..6u32 {
        c.send_move(
            10_000 + step,
            Vec3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
        );
        let wait = Duration::from_secs(1);
        msgs.extend(watch_until(&mut c, wait, &mut at, |m| targeted(m, second, me)).await);
        if targeted(&msgs, second, me) {
            break;
        }
    }
    assert!(
        targeted(&msgs, second, me),
        "in plain sight again, the Rogue is found through the fight: {msgs:?}"
    );
}

/// Helping is noticing, through the tick: whoever a creature has merely come for is on
/// no list of its. A gnoll notices A, who does nothing. A second gnoll, blind past a
/// third of a metre, comes to its help against A. B, standing by, kills the helper with
/// one spell. B answers for that in standing with the gnolls; A, who never touched it,
/// is told of no standing at all. (With a token of hate written for the helper, A paid
/// as B did, and was hunted for as long as B kept it busy.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whoever_a_camp_came_for_answers_for_no_kill_they_had_no_part_in() {
    let h = start_both().await;
    // B first, 10 m east of where A will stand: in view of it all, in nobody's sight.
    let (b_session, b_id, _stale) =
        provision_client(&h.auth_url, "kinkiller", "kinkillera", "Human", "Cleric").await;
    set_char_level(&h.db_url, b_id, 20).await;
    seed_position(&h.db_url, b_id, -812.0, 739.0).await;
    let b_token = request_world_token(&h.auth_url, &b_session, b_id).await;
    let mut b = WorldClient::start(b_token, &b_session, b_id).await;
    let (mut a, a_id) = gm_at(&h, "kinbystander", "Cleric", 20, -822.0, 739.0).await;
    let (mut a_at, mut b_at) = (HashMap::new(), HashMap::new());
    let _ = watch(&mut b, Duration::from_millis(500), &mut b_at).await;

    // The first sees 5 m and appears 3 m from A: it sets upon A.
    a.send_dev_spawn("Gnoll Raider", 1, 5000.0, 0, 0.0, 5.0);
    let seeded = watch_until(&mut a, LONG, &mut a_at, |m| {
        spawns_named(m, "Gnoll Raider")
            .first()
            .is_some_and(|(id, _)| targeted(m, *id, a_id))
    })
    .await;
    let first = spawns_named(&seeded, "Gnoll Raider");
    assert_eq!(first.len(), 1, "one gnoll: {seeded:?}");
    let first = first[0].0;
    assert!(targeted(&seeded, first, a_id), "it notices A: {seeded:?}");
    // The second sees a third of a metre and has three hit points.
    a.send_dev_spawn("Gnoll Raider", 1, 3.0, 0, 0.0, 0.3);
    let msgs = watch_until(&mut a, LONG, &mut a_at, |m| {
        spawns_named(m, "Gnoll Raider")
            .iter()
            .any(|(id, _)| *id != first && targeted(m, *id, a_id))
    })
    .await;
    let helper = spawns_named(&msgs, "Gnoll Raider")
        .into_iter()
        .map(|(id, _)| id)
        .find(|id| *id != first)
        .unwrap_or_else(|| panic!("a second gnoll: {msgs:?}"));
    assert!(
        targeted(&msgs, helper, a_id),
        "it comes to the first one's help against A: {msgs:?}"
    );

    // B kills the helper. A has done nothing to it.
    let _ = watch(&mut a, Duration::from_millis(300), &mut a_at).await;
    b.send_cast_spell("Smite", Some(helper));
    let died = |msgs: &[ServerWorldMsg]| {
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::EntityDied { id } if *id == helper))
    };
    let standing = |msgs: &[ServerWorldMsg]| {
        msgs.iter().any(|m| {
            matches!(m, ServerWorldMsg::FactionUpdate { faction_id, .. }
                if faction_id == "gnoll_raiders")
        })
    };
    let b_heard = watch_until(&mut b, LONG, &mut b_at, |m| died(m) && standing(m)).await;
    assert!(died(&b_heard), "one Smite kills it: {b_heard:?}");
    assert!(
        standing(&b_heard),
        "B answers for the kill in standing with the gnolls: {b_heard:?}"
    );
    let a_heard = watch(&mut a, Duration::from_secs(2), &mut a_at).await;
    assert!(died(&a_heard), "A saw it die: {a_heard:?}");
    assert!(
        !a_heard
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::FactionUpdate { .. })),
        "A, whom it had only come for, answers for nothing: {a_heard:?}"
    );
}

/// A fight with a pet is a fight: the tick's list of who may be fought holds pets as
/// well as players. A Necromancer sends its skeleton at one of two gnolls that stand
/// together, blind past a third of a metre. The one struck turns on the skeleton, and
/// the other, untouched, comes for the skeleton too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fight_with_a_pet_is_a_fight_its_kind_takes_up() {
    let h = start_both().await;
    // Summon Skeleton is a level 6 spell.
    let (mut c, me) = gm_at(&h, "kinpet", "Necromancer", 6, -822.0, 739.0).await;
    let mut at = HashMap::new();
    // Summoned first, in peace: a 3 s cast.
    c.send_cast_start("Summon Skeleton", 3.0);
    let _ = watch(&mut c, Duration::from_millis(3_100), &mut at).await;
    c.send_cast_spell("Summon Skeleton", None);
    let its_pet = |msgs: &[ServerWorldMsg]| {
        msgs.iter().find_map(|m| match m {
            ServerWorldMsg::PetSpawn { id, owner, .. } if *owner == me as u64 => Some(*id),
            _ => None,
        })
    };
    let summoned = watch_until(&mut c, LONG, &mut at, |m| its_pet(m).is_some()).await;
    let pet = its_pet(&summoned).unwrap_or_else(|| panic!("a skeleton: {summoned:?}"));

    for _ in 0..2 {
        c.send_dev_spawn("Gnoll Raider", 1, 5000.0, 1, 0.0, 0.3);
    }
    let mut seeded = watch_until(&mut c, LONG, &mut at, |m| {
        spawns_named(m, "Gnoll Raider").len() == 2
    })
    .await;
    seeded.extend(watch(&mut c, Duration::from_secs(1), &mut at).await);
    let gnolls = spawns_named(&seeded, "Gnoll Raider");
    assert_eq!(gnolls.len(), 2, "two gnolls: {seeded:?}");
    let turned = |msgs: &[ServerWorldMsg], mob: u64| {
        msgs.iter().any(
            |m| matches!(m, ServerWorldMsg::EntityTarget { id, target: Some(_) } if *id == mob),
        )
    };
    assert!(
        !turned(&seeded, gnolls[0].0) && !turned(&seeded, gnolls[1].0),
        "neither notices anybody by itself: {seeded:?}"
    );

    c.send_pet_command(protocol::world::pet_command::ATTACK, Some(gnolls[0].0));
    let on_pet = |msgs: &[ServerWorldMsg], mob: u64| {
        msgs.iter().any(|m| {
            matches!(m, ServerWorldMsg::EntityTarget { id, target: Some(t) }
                if *id == mob && *t == pet)
        })
    };
    let msgs = watch_until(&mut c, LONG, &mut at, |m| {
        on_pet(m, gnolls[0].0) && on_pet(m, gnolls[1].0)
    })
    .await;
    assert!(
        on_pet(&msgs, gnolls[0].0),
        "the gnoll the skeleton strikes turns on it: {msgs:?}"
    );
    assert!(
        on_pet(&msgs, gnolls[1].0),
        "and the gnoll beside it comes for the skeleton too: {msgs:?}"
    );
}

/// A named creature a GM spawns helps as the camp's does, too. From the air (nothing
/// notices a flier) a GM drops a Gnoll Raider that can neither walk nor see and Greth
/// Bonecrusher, who sees 10 m, on one spot; flies some 20 m off and lands, unnoticed;
/// and smites the Raider. Greth, untouched and out of his own sight of the caster, comes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gms_named_spawn_helps_its_kind_as_the_camps_does() {
    let h = start_both().await;
    let (mut c, me) = gm_at(&h, "kingreth", "Cleric", 20, -822.0, 739.0).await;
    let mut at = HashMap::new();
    c.send_gm_command("fly 20");
    let up = watch_until(&mut c, LONG, &mut at, |m| said(m, "You take to the air")).await;
    assert!(said(&up, "You take to the air"), "in the air: {up:?}");
    c.send_dev_spawn("Gnoll Raider", 1, 5000.0, 0, 0.0, 0.3);
    // (A named creature's numbers are the server's own; these are not read.)
    c.send_dev_spawn("Greth Bonecrusher", 1, 1.0, 0, 0.0, 0.0);
    let seeded = watch_until(&mut c, LONG, &mut at, |m| {
        spawns_named(m, "Gnoll Raider").len() == 1
            && spawns_named(m, "Greth Bonecrusher").len() == 1
    })
    .await;
    let raider = spawns_named(&seeded, "Gnoll Raider");
    let greth = spawns_named(&seeded, "Greth Bonecrusher");
    assert_eq!((raider.len(), greth.len()), (1, 1), "both: {seeded:?}");
    let (raider, (greth, greth_at)) = (raider[0].0, greth[0]);

    // South, away from them (they are 3 m north), until 17 m off; then down.
    let mut seq = 1;
    let deadline = Instant::now() + LONG;
    while at.get(&(me as u64)).is_none_or(|p| p.z < 739.0 + 17.0) {
        assert!(
            Instant::now() < deadline,
            "the flier gets there: {:?}",
            at.get(&(me as u64))
        );
        c.send_move(
            seq,
            Vec3 {
                x: 0.0,
                y: 0.0,
                z: 1.0,
            },
        );
        seq += 1;
        let _ = watch(&mut c, Duration::from_millis(50), &mut at).await;
    }
    c.send_move(
        seq,
        Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
    );
    c.send_gm_command("fly off");
    let mut down = watch_until(&mut c, LONG, &mut at, |m| said(m, "You stop flying")).await;
    assert!(said(&down, "You stop flying"), "on the ground: {down:?}");
    // On the ground for a second, and nobody has seen the caster.
    down.extend(watch(&mut c, Duration::from_secs(1), &mut at).await);
    let own = at.get(&(me as u64)).copied().expect("the caster's place");
    let off = flat_dist(own, greth_at);
    assert!(
        (14.0..=29.0).contains(&off),
        "out of Greth's 10 m and inside a spell's 30: {off}"
    );
    assert!(
        !targeted(&seeded, greth, me) && !targeted(&down, greth, me),
        "Greth has not seen the caster: {down:?}"
    );

    c.send_cast_spell("Smite", Some(raider));
    let msgs = watch_until(&mut c, LONG, &mut at, |m| {
        targeted(m, raider, me) && targeted(m, greth, me)
    })
    .await;
    assert!(
        targeted(&msgs, raider, me),
        "the smitten Raider turns on the caster: {msgs:?}"
    );
    assert!(
        targeted(&msgs, greth, me),
        "Greth comes to the Raider's help: {msgs:?}"
    );
}
