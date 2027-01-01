//! Death: the dead's refusals, respawn, the corpse and looting it, resurrection.

use crate::common::*;

/// The dead-state gate says its line once per death, not once per refused
/// message (2026-10-26: Trigger Death filled the chat with it eight times),
/// and lets a target change through: clicking things while dead is natural and
/// harmless. A new death says it again. On the previous gate the target change
/// drew a line and three refused messages drew three.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_dead_are_told_once_per_death() {
    let h = start_both().await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "deadonce", "Onceler", "Human", "Warrior").await;
    let token = gm_world_token(&h.auth_url, &h.db_url, "deadonce", &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let me = char_id as u64;

    let die = |a: &mut WorldClient| a.send_damage_self(1_000_000);
    die(&mut a);
    a.wait_for(
        CHANNEL_SYSTEM,
        Duration::from_secs(3),
        |m| matches!(m, ServerWorldMsg::HealthUpdate { id, hp, .. } if *id == me && *hp <= 0.01),
    )
    .await
    .expect("the dev damage kills");
    a.collect_for(Duration::from_millis(500)).await;

    send_msg(
        &mut a.client,
        CHANNEL_SYSTEM,
        &ClientWorldMsg::SetTarget { target_id: None },
    );
    let msgs = a.collect_for(Duration::from_millis(800)).await;
    assert_eq!(
        dead_lines(&msgs),
        0,
        "a target change is allowed while dead"
    );

    for _ in 0..3 {
        a.send_sit();
    }
    let msgs = a.collect_for(Duration::from_millis(1200)).await;
    assert_eq!(
        dead_lines(&msgs),
        1,
        "three refused messages, one line; got {:?}",
        system_lines(&msgs)
    );

    a.send_sit();
    let msgs = a.collect_for(Duration::from_millis(800)).await;
    assert_eq!(dead_lines(&msgs), 0, "still the same death: no more lines");

    // Alive again, then a new death: told once more.
    a.send_respawn();
    a.wait_for(
        CHANNEL_SYSTEM,
        Duration::from_secs(3),
        |m| matches!(m, ServerWorldMsg::HealthUpdate { id, hp, .. } if *id == me && *hp > 0.01),
    )
    .await
    .expect("the respawn restores some HP");
    die(&mut a);
    a.wait_for(
        CHANNEL_SYSTEM,
        Duration::from_secs(3),
        |m| matches!(m, ServerWorldMsg::HealthUpdate { id, hp, .. } if *id == me && *hp <= 0.01),
    )
    .await
    .expect("the second death");
    a.collect_for(Duration::from_millis(500)).await;
    a.send_sit();
    a.send_sit();
    let msgs = a.collect_for(Duration::from_millis(1200)).await;
    assert_eq!(dead_lines(&msgs), 1, "a new death is told once again");
}

/// Phase 1 finding 3 â€” the Respawn dead-check. A LIVING player's Respawn must be a
/// no-op (the exploit spammed it to floor HP at 25% for near-invulnerability); a
/// DEAD player's Respawn must still restore ~25% (the legit path). Drives the real
/// flow: connect at full HP, Respawn (rejected), DeathBroadcast (kill), Respawn
/// (restores). HP is observed via HealthUpdate. ~25% is the Respawn floor value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn respawn_requires_being_dead() {
    let h = start_both().await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "respawner", "Respawna", "Human", "Warrior").await;
    let token = gm_world_token(&h.auth_url, &h.db_url, "respawner", &session, char_id).await;
    let mut c = WorldClient::start(token, &session, char_id).await;
    let cid = char_id as u64;

    // (1) LIVING player: Respawn must NOT floor HP. We start at full HP and take no
    //     damage, so a ~25% HealthUpdate would only come from a wrongly-honored Respawn.
    c.send_respawn();
    let floored = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::HealthUpdate { id, hp, max_hp }
                if *id == cid && *hp >= *max_hp * 0.2 && *hp <= *max_hp * 0.3)
        })
        .await;
    assert!(
        floored.is_none(),
        "a living player's Respawn must be a no-op, not a floor to 25% (finding 3)"
    );

    // (2) Legit path intact: die (DeathBroadcast -> kill_player -> hp 0) ...
    c.send_death();
    let dead = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::HealthUpdate { id, hp, .. } if *id == cid && *hp <= 0.01)
        })
        .await;
    assert!(
        dead.is_some(),
        "DeathBroadcast should kill the player (hp -> 0)"
    );

    // ... then Respawn now restores HP to ~25%.
    c.send_respawn();
    let respawned = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::HealthUpdate { id, hp, max_hp }
                if *id == cid && *hp >= *max_hp * 0.2 && *hp <= *max_hp * 0.3)
        })
        .await;
    assert!(
        respawned.is_some(),
        "a dead player's Respawn should still restore HP to ~25%"
    );
}

// Dead-XP gate (decided 2026-09-19): a group member lying dead beside the
// mob collects NOTHING â€” no XP share, no quest tick, and no dilution of the
// pool. B groups with A and dies at A's feet; A then solo-kills a
// dev-spawned mob. A's XpGained must be the FULL solo amount (263 for a
// level-1 mob â€” not the 157 a two-way group split would pay), and B must
// see no positive XpGained at all. The range half of the eligibility rule
// rides the same `eligible` closure in `award_kill`, so this test covers
// the mechanism for both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dead_group_member_gets_no_xp_share() {
    let h = start_both().await;

    // A needs is_gm for the dev-spawn; re-mint the token after the grant so
    // the flag rides it (same pattern as the AOE test).
    let (a_session, a_char_id, _stale_token) =
        provision_client(&h.auth_url, "xpsolo", "Xpsolo", "Human", "Warrior").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "xpsolo", true)
        .await
        .expect("set is_gm");
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let (b_session, b_char_id, _b_stale) =
        provision_client(&h.auth_url, "xpdead", "Xpdead", "Elf", "Cleric").await;

    master_weapon_skill(&h.db_url, a_char_id, "hand_to_hand").await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let b_token = gm_world_token(&h.auth_url, &h.db_url, "xpdead", &b_session, b_char_id).await;
    let mut b = WorldClient::start(b_token, &b_session, b_char_id).await;
    let _ = b_char_id;

    // Group up: A invites by name, B accepts by A's id, A sees the roster.
    a.send_group_invite("Xpdead");
    for _ in 0..3 {
        tick_one(&mut a.client, &mut a.transport);
        next_tick().await;
    }
    b.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
        matches!(m, ServerWorldMsg::GroupInvited { from_id, .. }
            if *from_id == a_char_id as u64)
    })
    .await
    .expect("B receives the group invite");
    b.send_group_accept(a_char_id as u64);
    // Pump B so the accept actually reaches the wire (wait_for only ticks
    // the client it is called on).
    for _ in 0..4 {
        tick_one(&mut b.client, &mut b.transport);
        next_tick().await;
    }
    a.wait_for(
        CHANNEL_SYSTEM,
        Duration::from_secs(3),
        |m| matches!(m, ServerWorldMsg::GroupRoster { members, .. } if members.len() == 2),
    )
    .await
    .expect("A sees the two-member roster");

    // B dies right here at the spawn â€” a corpse beside the coming kill,
    // the exact scenario the pure-proximity rule would have paid.
    b.send_death();
    for _ in 0..6 {
        tick_one(&mut b.client, &mut b.transport);
        next_tick().await;
    }

    // A conjures a level-1 dummy that walks to A on its own (aggro 12,
    // 1 dmg so its swings are harmless), then kills it with paced swings
    // (the swing-rate limiter drops anything faster than the 1.65 s
    // unhasted bare-hand gate). 10 HP vs ~5-8 per swing = 2-3 landed hits. Same
    // shape as player_attack_kills_enemy_and_corpse_despawns: waiting for
    // ITS hit on us proves it closed into melee range first.
    a.send_dev_spawn("XP Filter Dummy", 1, 10.0, 1, 1.8, 12.0);
    let spawn_evt = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. }
                if mob_name == "XP Filter Dummy")
        })
        .await
        .expect("the dev-spawned dummy fans an EnemySpawn");
    let enemy_id: u64 = match spawn_evt {
        ServerWorldMsg::EnemySpawn { id, .. } => id,
        _ => unreachable!(),
    };
    // Wait for the dummy's swing on us (proves melee adjacency) while
    // pumping BOTH transports â€” a one-sided wait leaves B's socket
    // unserviced under the 20 Hz position fan (the 2026-09-16 starvation
    // class), and a B disconnect would make the no-leak assertion below
    // vacuous (an offline B was already excluded before this change).
    let deadline = Instant::now() + Duration::from_secs(35);
    let mut adjacent = false;
    'adjacency: while Instant::now() < deadline {
        tick_one(&mut a.client, &mut a.transport);
        tick_one(&mut b.client, &mut b.transport);
        while let Some(bytes) = a.client.receive_message(CHANNEL_SYSTEM) {
            if let Ok((msg, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                if matches!(msg, ServerWorldMsg::Hit { attacker, .. } if attacker == enemy_id) {
                    adjacent = true;
                    break 'adjacency;
                }
            }
        }
        next_tick().await;
    }
    assert!(adjacent, "the dummy walks into melee and swings");

    const SWING_GAP: Duration = Duration::from_millis(1800);
    for _ in 0..6 {
        a.send_attack(enemy_id, "", false, DamageType::Physical);
        let until = Instant::now() + SWING_GAP;
        while Instant::now() < until {
            tick_one(&mut a.client, &mut a.transport);
            tick_one(&mut b.client, &mut b.transport);
            next_tick().await;
        }
    }

    // A collects the FULL solo amount: the dead member neither shares nor
    // dilutes (263 = kill_xp(1); a leaked two-way split would pay 157).
    let xp_evt = a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(5),
            |m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0),
        )
        .await
        .expect("the living killer still collects");
    if let ServerWorldMsg::XpGained { amount, .. } = xp_evt {
        assert_eq!(
            amount, 263,
            "dead member must not dilute the pool: solo 263, not a 157 split"
        );
    }

    // B (dead, still connected under the death lock) gets nothing. The
    // connect-time bar seed is amount 0, so filter on positive amounts.
    let leak = b
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(2),
            |m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0),
        )
        .await;
    assert!(
        leak.is_none(),
        "a dead group member must receive no XP share"
    );
}

/// Corpse auto-re-equip (the cursor epic's slice 2). A Warrior wearing a
/// cloth cap (head, slot 2) and a cloth robe (chest, slot 3) and carrying
/// bread dies, respawns, and loots the corpse: the cap and robe go straight
/// back onto slots 2 and 3 (an InventoryDelta to "equip" for each, the
/// client's ordinary equip path), the bread goes to a base slot, and the
/// worn rows are what the database holds afterwards. On the previous code all
/// three landed in the bags.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn looting_your_own_corpse_puts_your_gear_back_on() {
    const CAP: &str = "res://data/loot/items/cloth_cap.tres";
    const ROBE: &str = "res://data/loot/items/cloth_robe.tres";
    let h = start_both().await;
    let (session, char_id, _) =
        provision_client(&h.auth_url, "rewear", "Rewear", "Human", "Warrior").await;
    give_char_item(&h.db_url, char_id, "equip", 2, CAP, 1).await;
    give_char_item(&h.db_url, char_id, "equip", 3, ROBE, 1).await;
    give_char_item(&h.db_url, char_id, "base", 0, BREAD, 2).await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "rewear", true)
        .await
        .expect("set is_gm");
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    a.pump_for(Duration::from_millis(300)).await;

    a.send_damage_self(1_000_000);
    let contents = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
            matches!(m, ServerWorldMsg::CorpseContents { .. })
        })
        .await
        .expect("dying leaves a corpse and its owner is told what is on it");
    let ServerWorldMsg::CorpseContents {
        corpse_id, items, ..
    } = contents
    else {
        unreachable!()
    };
    assert_eq!(
        items.len(),
        3,
        "cap, robe and bread are on the corpse: {items:?}"
    );
    assert_eq!(
        items[0].0, CAP,
        "worn gear first on the corpse, in paperdoll order"
    );
    assert_eq!(items[1].0, ROBE);

    a.send_respawn();
    a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
        matches!(m, ServerWorldMsg::Teleport { .. })
    })
    .await
    .expect("respawned at the bind, beside the corpse");

    a.send_loot_all(corpse_id);
    let mut msgs = Vec::new();
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        tick_one(&mut a.client, &mut a.transport);
        while let Some(bytes) = a.client.receive_message(CHANNEL_SYSTEM) {
            if let Ok((msg, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                msgs.push(msg);
            }
        }
        next_tick().await;
    }
    let equip_delta = |slot: u32, path: &str| {
        msgs.iter().any(|m| {
            matches!(m, ServerWorldMsg::InventoryDelta { location, slot: s, item_path: Some(p), .. }
            if location == "equip" && *s == slot && p == path)
        })
    };
    assert!(equip_delta(2, CAP), "the cap goes back on the head");
    assert!(equip_delta(3, ROBE), "the robe goes back on the chest");
    assert!(
        msgs.iter().any(
            |m| matches!(m, ServerWorldMsg::InventoryDelta { location, item_path: Some(p), .. }
            if location == "base" && p == BREAD)
        ),
        "the carried bread goes to the bags"
    );
    assert!(
        !msgs.iter().any(
            |m| matches!(m, ServerWorldMsg::InventoryDelta { location, item_path: Some(p), .. }
            if location != "equip" && (p == CAP || p == ROBE))
        ),
        "the worn gear does not also land in the bags"
    );

    // Persisted with the loot, in one transaction.
    let worn: Vec<(i64, String)> = sqlx::query_as(
        "SELECT slot, item_path FROM character_items WHERE char_id = ?1 AND location = 'equip' ORDER BY slot",
    )
    .bind(char_id)
    .fetch_all(&pool)
    .await
    .expect("read worn rows");
    assert_eq!(
        worn,
        vec![(2, CAP.to_string()), (3, ROBE.to_string())],
        "the database holds the gear as worn"
    );
    a.send_disconnect();
    a.pump_for(Duration::from_millis(200)).await;
}

/// A dies where it stands, and stands up again at its bind, which is the same
/// spot, or lies there yet; and B, a Cleric of 20 who has the body in reach,
/// casts the six-second resurrection on it. Returns the body, with the offer
/// for it made to A.
async fn offered_their_body(a: &mut WorldClient, b: &mut WorldClient, stands_up: bool) -> u64 {
    a.send_damage_self(1_000_000);
    let contents = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
            matches!(m, ServerWorldMsg::CorpseContents { .. })
        })
        .await
        .expect("dying leaves a corpse");
    let ServerWorldMsg::CorpseContents { corpse_id, .. } = contents else {
        unreachable!()
    };
    if stands_up {
        stand_up(a).await;
    }
    b.send_cast_start("Resurrection (Minor)", 6.0);
    pump_both_for(a, b, Duration::from_millis(6_000) + CAST_RELEASE_MARGIN).await;
    b.send_cast_spell("Resurrection (Minor)", Some(corpse_id));
    pump_both_for(a, b, Duration::from_millis(100)).await;
    let offer = a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(5),
            |m| matches!(m, ServerWorldMsg::ResurrectOffer { corpse_id: c, .. } if *c == corpse_id),
        )
        .await
        .expect("the owner is offered the resurrection");
    let ServerWorldMsg::ResurrectOffer { xp_percent, .. } = offer else {
        unreachable!()
    };
    assert_eq!(xp_percent, 25);
    corpse_id
}

async fn stand_up(a: &mut WorldClient) {
    a.send_respawn();
    a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
        matches!(m, ServerWorldMsg::Teleport { .. })
    })
    .await
    .expect("respawned");
}

/// What comes of an accept that does not go through: its player is told `why`,
/// and has the offer again, since the window it was answered in is gone.
async fn offered_again(a: &mut WorldClient, corpse: u64, why: &str) {
    let within = Duration::from_secs(3);
    let moved = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::Teleport { .. });
    let told = a
        .wait_for(CHANNEL_SYSTEM, within, |m| is_line(m, why) || moved(m))
        .await;
    assert!(
        matches!(told, Some(ServerWorldMsg::ChatMessage { .. })),
        "told why, and moved nowhere: {told:?}"
    );
    let offered = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::ResurrectOffer { .. });
    let again = a
        .wait_for(CHANNEL_SYSTEM, within, |m| offered(m) || moved(m))
        .await;
    let Some(ServerWorldMsg::ResurrectOffer {
        corpse_id,
        caster_name,
        xp_percent,
    }) = again
    else {
        panic!("offered again, and nowhere else: {again:?}");
    };
    assert_eq!(
        (corpse_id, caster_name.as_str(), xp_percent),
        (corpse, "Ressb", 25)
    );
}

/// Resurrection sickness (the corpse plan's slice 3; the P99 design, user call
/// 2026-10-15). A dies; B, a Cleric 20, casts Resurrection (Minor) on the
/// body; A accepts, which has to wait until A is back on its feet, is in no
/// fall that kills, and has struck no other player for ten seconds. A is
/// summoned, told "You are exhausted.", lands at a quarter of its max HP with
/// no mana, and its buff snapshot carries the five-minute sickness.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_resurrection_leaves_its_sickness() {
    let h = start_both().await;
    let (a_session, a_char_id, _) =
        provision_client(&h.auth_url, "ressick_a", "Ressa", "Human", "Warrior").await;
    let (b_session, b_char_id, _) =
        provision_client(&h.auth_url, "ressick_b", "Ressb", "Human", "Cleric").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "ressick_a", true)
        .await
        .expect("set is_gm");
    set_char_level(&h.db_url, b_char_id, 20).await;
    let a_token = request_world_token(&h.auth_url, &a_session, a_char_id).await;
    let b_token = request_world_token(&h.auth_url, &b_session, b_char_id).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let mut b = WorldClient::start(b_token, &b_session, b_char_id).await;
    pump_both_for(&mut a, &mut b, Duration::from_millis(300)).await;

    // The dead are not raised where they lie: it was spent on them, and they woke at the bind
    // point all the same.
    let corpse_id = offered_their_body(&mut a, &mut b, false).await;
    a.send_resurrect_accept(corpse_id, true);
    let dead = "You are still dead. Accept again when you are back on your feet.";
    offered_again(&mut a, corpse_id, dead).await;
    stand_up(&mut a).await;

    // Nor are those whom the fall they are in kills: an accept in mid-air lands them first.
    a.send_dev_fling(90.0);
    let flung = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::Teleport { .. });
    let flung = a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), flung);
    assert!(flung.await.is_some());
    a.send_resurrect_accept(corpse_id, true);
    offered_again(&mut a, corpse_id, dead).await;
    stand_up(&mut a).await;

    // Nor out of a fight with another player: struck and gone in one tick, B could strike
    // nobody back.
    for seat in [&mut a, &mut b] {
        seat.send_pvp_toggle(true);
        let on = |m: &ServerWorldMsg| is_line(m, "PvP override: on");
        let on = seat.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), on);
        assert!(on.await.is_some());
    }
    a.send_attack(b_char_id as u64, "", false, DamageType::Physical);
    a.send_resurrect_accept(corpse_id, true);
    let fighting = "You cannot go to your body while you, your pet or a spell of yours is \
                    fighting another player. Accept again ten seconds after the last blow.";
    offered_again(&mut a, corpse_id, fighting).await;
    let struck_by = Instant::now();
    while struck_by.elapsed() < Duration::from_millis(10_300) {
        pump_both_for(&mut a, &mut b, Duration::from_millis(500)).await;
    }

    // A accepts: summoned, told, and sick for five minutes.
    a.send_resurrect_accept(corpse_id, true);
    pump_both_for(&mut a, &mut b, Duration::from_millis(100)).await;
    let mut msgs = Vec::new();
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        tick_one(&mut a.client, &mut a.transport);
        tick_one(&mut b.client, &mut b.transport);
        while let Some(bytes) = a.client.receive_message(CHANNEL_SYSTEM) {
            if let Ok((msg, _)) =
                bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg())
            {
                msgs.push(msg);
            }
        }
        next_tick().await;
    }
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ServerWorldMsg::Teleport { .. })),
        "the accept summons the player to the corpse"
    );
    let sickness = msgs.iter().find_map(|m| match m {
        ServerWorldMsg::BuffSnapshot { target, buffs } if *target == a_char_id as u64 => buffs
            .iter()
            .find(|(name, _)| name == "Resurrection Sickness")
            .map(|(_, remaining)| *remaining),
        _ => None,
    });
    let remaining = sickness.expect("the owner's buff snapshot carries Resurrection Sickness");
    assert!(
        (295.0..=300.0).contains(&remaining),
        "the sickness lasts five minutes from the accept, got {remaining}"
    );
    assert!(
        msgs.iter().any(|m| matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text == "You are exhausted.")),
        "the owner is told EQ's line"
    );
    // The landing: a quarter of max HP, no mana, both told at once. Regen
    // fans its own updates through the window, so look for the landing
    // values rather than the last word.
    let hp_updates: Vec<(f32, f32)> = msgs
        .iter()
        .filter_map(|m| match m {
            ServerWorldMsg::HealthUpdate { id, hp, max_hp } if *id == a_char_id as u64 => {
                Some((*hp, *max_hp))
            }
            _ => None,
        })
        .collect();
    assert!(
        hp_updates
            .iter()
            .any(|(hp, max_hp)| (hp - max_hp * 0.25).abs() < 1.0),
        "lands at a quarter of max HP; saw {hp_updates:?}"
    );
    let mp_updates: Vec<f32> = msgs
        .iter()
        .filter_map(|m| match m {
            ServerWorldMsg::ManaUpdate { id, mp, .. } if *id == a_char_id as u64 => Some(*mp),
            _ => None,
        })
        .collect();
    assert!(
        mp_updates.contains(&0.0),
        "lands with no mana; saw {mp_updates:?}"
    );
    a.send_disconnect();
    b.send_disconnect();
    a.pump_for(Duration::from_millis(200)).await;
    b.pump_for(Duration::from_millis(200)).await;
}

/// Whoever goes to their body has nobody fight on for them where they were:
/// their pet, sent at another player and not there yet, struck them with its
/// owner out of their reach, and went on at it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whoever_is_raised_has_their_pet_called_off() {
    use protocol::world::pet_command::ATTACK;
    let h = start_both().await;
    let (mut a, a_id) = gm_at(&h, "raised", "Beast Master", 20, 0.0, 0.0).await;
    let (mut b, b_id) = gm_at(&h, "raiser", "Cleric", 20, 12.0, 0.0).await;
    for seat in [&mut a, &mut b] {
        seat.send_pvp_toggle(true);
        let on = |m: &ServerWorldMsg| is_line(m, "PvP override: on");
        let on = seat.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), on);
        assert!(on.await.is_some());
    }
    let body = offered_their_body(&mut a, &mut b, true).await;

    a.send_pet_command(ATTACK, Some(b_id as u64));
    a.send_resurrect_accept(body, true);
    let within = Duration::from_secs(3);
    let raised = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::Teleport { .. });
    let raised = wait_on_a_pumping_b(&mut a, &mut b, within, raised).await;
    assert!(raised.is_some(), "nobody had struck anybody");
    // (Twelve metres off: a warder that was not called off is there by now.)
    let struck = |m: &ServerWorldMsg| match m {
        ServerWorldMsg::Hit { target, .. } | ServerWorldMsg::Miss { target, .. } => {
            *target == b_id as u64
        }
        _ => false,
    };
    let struck = wait_on_a_pumping_b(&mut a, &mut b, Duration::from_secs(6), struck).await;
    assert!(struck.is_none(), "{a_id}'s warder goes on: {struck:?}");
}

/// The starting kit and death (rule I5's other half): NO DROP never leaves its
/// holder, but it does go onto the holder's own corpse like any worn gear, and
/// looting that corpse puts the sword, shirt and pants back on their slots.
/// The books balance through the death and the loot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_starting_kit_comes_back_off_its_owners_corpse() {
    const SWORD: &str = "res://data/loot/items/trainees_sword.tres";
    const SHIRT: &str = "res://data/loot/items/ragged_shirt.tres";
    const PANTS: &str = "res://data/loot/items/ragged_pants.tres";
    let h = start_both().await;
    let (session, char_id, _) =
        provision_client_dressed(&h.auth_url, "kitdie", "Kitdie", "Human", "Warrior").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "kitdie", true)
        .await
        .expect("set is_gm");
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    a.pump_for(Duration::from_millis(300)).await;

    a.send_damage_self(1_000_000);
    let contents = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
            matches!(m, ServerWorldMsg::CorpseContents { .. })
        })
        .await
        .expect("dying leaves a corpse");
    let ServerWorldMsg::CorpseContents {
        corpse_id, items, ..
    } = contents
    else {
        unreachable!()
    };
    let on_corpse: Vec<&str> = items.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        on_corpse,
        vec![SWORD, SHIRT, PANTS],
        "the kit is on the corpse, in paperdoll order"
    );

    a.send_respawn();
    a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
        matches!(m, ServerWorldMsg::Teleport { .. })
    })
    .await
    .expect("respawned beside the corpse");
    a.send_loot_all(corpse_id);
    a.pump_for(Duration::from_secs(2)).await;

    let worn: Vec<(i64, String)> = sqlx::query_as(
        "SELECT slot, item_path FROM character_items WHERE char_id = ?1 AND location = 'equip' ORDER BY slot",
    )
    .bind(char_id)
    .fetch_all(&pool)
    .await
    .expect("read worn rows");
    assert_eq!(
        worn,
        vec![
            (0, SWORD.to_string()),
            (3, SHIRT.to_string()),
            (4, PANTS.to_string())
        ],
        "the kit is worn again"
    );
    a.send_disconnect();
    a.pump_for(Duration::from_millis(300)).await;
    assert!(
        ledger_mismatches(&h.db_url).await.is_empty(),
        "the books balance through the death and the loot"
    );
}

/// EQ's hate list: a mob whose target dies turns on the next player with hate on
/// it instead of walking home (where, since the evade, it would heal out from
/// under the group). A GM Cleric, the tank, Smites a passive dummy twice, a
/// second Cleric beside it once (half the hate, so even a crit cannot pull the
/// dummy: `SPELL_CRIT_MULT_MAX` is 2 and the threat switch needs 1.3x); the tank
/// dies to a dev `DamageSelf`; the dummy comes for the second Cleric. On the
/// previous server it dropped its target and walked home.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mob_whose_target_dies_turns_on_the_next_hater() {
    let h = start_both().await;
    let (sa, ca, _) =
        provision_client(&h.auth_url, "hatetank", "Hatetank", "Human", "Cleric").await;
    set_char_level(&h.db_url, ca, 5).await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "hatetank", true)
        .await
        .expect("set is_gm");
    let ta = request_world_token(&h.auth_url, &sa, ca).await;
    let mut a = WorldClient::start(ta, &sa, ca).await;
    a.pump_for(Duration::from_millis(300)).await;
    let (sb, cb, _) =
        provision_client(&h.auth_url, "hateheal", "Hateheal", "Human", "Cleric").await;
    set_char_level(&h.db_url, cb, 5).await;
    seed_position(&h.db_url, cb, 4.0, 4.0).await;
    let tb = request_world_token(&h.auth_url, &sb, cb).await;
    let mut b = WorldClient::start(tb, &sb, cb).await;
    b.pump_for(Duration::from_millis(300)).await;
    let (tank, healer) = (ca as u64, cb as u64);

    a.send_dev_spawn("Hate Dummy", 1, 500.0, 0, 3.0, 0.5);
    let spawn = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == "Hate Dummy")
        })
        .await
        .expect("the dummy spawns");
    let ServerWorldMsg::EnemySpawn { id: dummy, .. } = spawn else {
        unreachable!()
    };

    // The tank's two Smites (Smite's own cooldown is 3 s), then the second
    // Cleric's one. Both clients serviced through the waits.
    a.send_cast_spell("Smite", Some(dummy));
    for _ in 0..2 {
        a.pump_for(Duration::from_millis(800)).await;
        b.pump_for(Duration::from_millis(800)).await;
    }
    a.send_cast_spell("Smite", Some(dummy));
    a.pump_for(Duration::from_millis(300)).await;
    b.send_cast_spell("Smite", Some(dummy));

    // Read the second Cleric's view up to the tank's death: the dummy must be
    // on the tank, or the test proves nothing.
    let mut last_target = None;
    let mut healer_hit = false;
    let mut refusals: Vec<String> = Vec::new();
    let end = Instant::now() + Duration::from_millis(800);
    while Instant::now() < end {
        for c in [&mut a, &mut b] {
            tick_one(&mut c.client, &mut c.transport);
        }
        while let Some(bytes) = b.client.receive_message(CHANNEL_SYSTEM) {
            match bincode::serde::decode_from_slice::<ServerWorldMsg, _>(&bytes, bincode_cfg()) {
                Ok((ServerWorldMsg::EntityTarget { id, target }, _)) if id == dummy => {
                    last_target = Some(target);
                }
                Ok((
                    ServerWorldMsg::Hit {
                        attacker, target, ..
                    },
                    _,
                )) if attacker == healer && target == dummy => {
                    healer_hit = true;
                }
                Ok((ServerWorldMsg::CastFail { reason, .. }, _)) => refusals.push(reason),
                _ => {}
            }
        }
        while a.client.receive_message(CHANNEL_SYSTEM).is_some() {}
        next_tick().await;
    }
    assert_eq!(
        last_target,
        Some(Some(tank)),
        "before the death the dummy is on the tank"
    );
    assert!(
        healer_hit,
        "the second Cleric's Smite landed, so it has hate (refusals: {refusals:?})"
    );

    a.send_damage_self(1_000_000);
    // `wait_for` services only the client it waits on: flush the tank's.
    a.pump_for(Duration::from_millis(100)).await;
    let turned = b
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EntityTarget { id, target: Some(t) } if *id == dummy && *t == healer)
        })
        .await;
    assert!(
        turned.is_some(),
        "with the tank dead the dummy turns on the other Cleric, who has hate on it"
    );
}

/// One death by the GM's own hand: the body it leaves, and what else came with it.
async fn one_death(c: &mut WorldClient) -> (u64, Vec<ServerWorldMsg>) {
    c.send_damage_self(1_000_000);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut heard = Vec::new();
    while Instant::now() < deadline {
        heard.extend(c.collect_for(Duration::from_millis(100)).await);
        let body = heard.iter().find_map(|m| match m {
            ServerWorldMsg::CorpseContents { corpse_id, .. } => Some(*corpse_id),
            _ => None,
        });
        if let Some(body) = body {
            heard.extend(c.collect_for(Duration::from_millis(100)).await);
            return (body, heard);
        }
    }
    panic!("a death leaves its body; heard {heard:?}");
}

/// The characters of one account leave ten bodies besides the newest
/// (`corpses::MAX_OLD_CORPSES_PER_ACCOUNT`). There was no limit, a body lies for a week, and a
/// griffon's feather had for nothing and thrown away in the air is a death every three seconds:
/// a client could heap the square full of them (found by the review of the free deeds,
/// 2026-12-30). A deleted character's goes first, whatever is on it, and nobody is told; then
/// the one with the least on it, so the gear of the first death still lies there after twelve,
/// and its owner is told. Everybody sees it go, and it is gone from the database too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_leaves_ten_bodies_and_never_loses_the_one_with_the_gear() {
    const CAP: &str = "res://data/loot/items/cloth_cap.tres";
    const TOO_MANY: &str = "You have left too many bodies behind: one of Manydeaths's is gone, \
                            with nothing on it. The one you have just left still lies there.";
    let h = start_both().await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    // A first character dies in its cap, leaves, and is deleted.
    let (session, first, _) =
        provision_client(&h.auth_url, "tenbody", "Firstlife", "Human", "Warrior").await;
    give_char_item(&h.db_url, first, "equip", 2, CAP, 1).await;
    let token = gm_world_token(&h.auth_url, &h.db_url, "tenbody", &session, first).await;
    let mut a = WorldClient::start(token, &session, first).await;
    a.pump_for(Duration::from_millis(300)).await;
    let (first_body, _) = one_death(&mut a).await;
    a.send_disconnect();
    a.pump_for(Duration::from_millis(500)).await;
    let account: i64 = sqlx::query_scalar("SELECT account_id FROM characters WHERE id = ?1")
        .bind(first)
        .fetch_one(&pool)
        .await
        .expect("the account");
    db::delete_character(&pool, account, first)
        .await
        .expect("the first character is deleted");

    // The next one on that account dies twelve times, the first time in a cap.
    let second = db::create_character(&pool, account, "Manydeaths", "Human", "Warrior")
        .await
        .expect("a second character");
    strip_starter_kit(&h.db_url, second).await;
    stand_on_the_plate(&h.db_url, second).await;
    give_char_item(&h.db_url, second, "equip", 2, CAP, 1).await;
    let token = request_world_token(&h.auth_url, &session, second).await;
    let mut b = WorldClient::start(token, &session, second).await;
    b.pump_for(Duration::from_millis(300)).await;
    let mut bodies: Vec<u64> = Vec::new();
    let (mut gone, mut told) = (Vec::new(), Vec::new());
    for death in 1..=12 {
        let (body, heard) = one_death(&mut b).await;
        bodies.push(body);
        for m in &heard {
            match m {
                ServerWorldMsg::EntityDespawn { id }
                    if *id == first_body || bodies.contains(id) =>
                {
                    gone.push((death, *id));
                }
                ServerWorldMsg::ChatMessage { text, .. } if text == TOO_MANY => told.push(death),
                _ => {}
            }
        }
        b.send_respawn();
        b.wait_for(CHANNEL_SYSTEM, Duration::from_secs(5), |m| {
            matches!(m, ServerWorldMsg::Teleport { .. })
        })
        .await
        .expect("respawned");
    }
    assert_eq!(
        gone,
        vec![(11, first_body), (12, bodies[1])],
        "the deleted one's when eleven old ones lie there, then the oldest empty one"
    );
    assert_eq!(told, vec![12], "told of one's own, and not of the other");

    let kept: Vec<i64> = sqlx::query_scalar("SELECT corpse_id FROM corpses ORDER BY corpse_id")
        .fetch_all(&pool)
        .await
        .expect("the bodies kept");
    let expected: Vec<i64> = bodies
        .iter()
        .filter(|id| **id != bodies[1])
        .map(|id| *id as i64)
        .collect();
    assert_eq!(kept, expected, "ten and the newest, the first among them");
    let caps_on: Vec<i64> =
        sqlx::query_scalar("SELECT corpse_id FROM corpse_items WHERE item_path = ?1")
            .bind(CAP)
            .fetch_all(&pool)
            .await
            .expect("the caps");
    assert_eq!(
        caps_on,
        vec![bodies[0] as i64],
        "the gear lies where it was left"
    );
}

/// The corpse run, with two thousand other bodies lying in the same place, which one client could
/// leave there in an evening. Whoever came in sight of such a heap was sent all of it at once,
/// and past 64 KB the connection ends, so nobody who arrived there stayed (found by the review of
/// the free deeds, 2026-12-30). A login among them, a death, a respawn out of sight of them and a
/// walk back into it now all leave the player connected, shown as many as there is room for; and
/// their own body is the first of them, with what is on it, both when they have walked near
/// enough to see it and at a login beside it. It is gone from their screen when they walk away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_heap_of_bodies_shuts_nobody_out_and_hides_nobodys_own() {
    const CAP: &str = "res://data/loot/items/cloth_cap.tres";
    const HEAP: i64 = 2_000;
    let h = start_with_a_heap_of_bodies(HEAP, 250.0, 80.0).await;
    let (session, char_id, _) =
        provision_client(&h.auth_url, "corperun", "Backagain", "Human", "Warrior").await;
    give_char_item(&h.db_url, char_id, "equip", 2, CAP, 1).await;
    // It dies in the third cell and comes back in the first, 6 m short of the second, from
    // where the third is in sight.
    set_char_pos(&h.db_url, char_id, 250.0, 80.0).await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    sqlx::query("UPDATE characters SET bind_x = 114.0, bind_z = 80.0 WHERE id = ?1")
        .bind(char_id)
        .execute(&pool)
        .await
        .expect("bind it there");

    /// The bodies among what was heard, in the order they were shown.
    fn bodies(msgs: &[ServerWorldMsg]) -> Vec<u64> {
        let of_one = |m: &ServerWorldMsg| match m {
            ServerWorldMsg::CorpseSpawn { corpse_id, .. } => Some(*corpse_id),
            _ => None,
        };
        msgs.iter().filter_map(of_one).collect()
    }
    /// Everything heard until `done` says it is enough, five seconds at most.
    async fn heard_until(
        c: &mut WorldClient,
        done: impl Fn(&[ServerWorldMsg]) -> bool,
    ) -> Vec<ServerWorldMsg> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut heard = Vec::new();
        while !done(&heard) && Instant::now() < deadline {
            heard.extend(c.collect_for(Duration::from_millis(100)).await);
        }
        heard.extend(c.collect_for(Duration::from_millis(300)).await);
        assert!(
            !c.client.is_disconnected(),
            "cut off: {:?}",
            c.client.disconnect_reason()
        );
        heard
    }
    let as_many_as_fit = |msgs: &[ServerWorldMsg]| {
        let n = bodies(msgs).len() as i64;
        assert!((300..HEAP).contains(&n), "{n} of {HEAP} bodies shown");
    };

    let token = gm_world_token(&h.auth_url, &h.db_url, "corperun", &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let msgs = heard_until(&mut a, |m| bodies(m).len() > 300).await;
    as_many_as_fit(&msgs);

    let (body, _) = one_death(&mut a).await;
    let with_the_cap = |msgs: &[ServerWorldMsg]| {
        msgs.iter().any(|m| {
            matches!(m, ServerWorldMsg::CorpseContents { corpse_id, items, .. }
                if *corpse_id == body && items.iter().any(|(path, _)| path == CAP))
        })
    };
    let gone_at = |msgs: &[ServerWorldMsg]| {
        msgs.iter()
            .rposition(|m| matches!(m, ServerWorldMsg::EntityDespawn { id } if *id == body))
    };
    a.send_respawn();
    let msgs = heard_until(&mut a, |m| gone_at(m).is_some()).await;
    // (While they lay there still, the heap may have been shown them once more.)
    let gone = gone_at(&msgs).expect("out of sight from where they are bound");
    let after = bodies(&msgs[gone..]);
    assert_eq!(after, Vec::<u64>::new(), "and so are the others");

    let at = |x: f32| Vec3 { x, y: 0.0, z: 80.0 };
    let mut seq = 1;
    walk_until_within(&mut a, &mut seq, char_id, at(114.0), at(130.0), 2.0).await;
    let msgs = heard_until(&mut a, with_the_cap).await;
    assert!(with_the_cap(&msgs), "in the next cell it is in sight");
    assert_eq!(bodies(&msgs).first(), Some(&body), "before all the others");
    as_many_as_fit(&msgs);

    // Away and in again, from where the heap is in sight.
    a.send_disconnect();
    a.pump_for(Duration::from_millis(500)).await;
    drop(a);
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let msgs = heard_until(&mut a, with_the_cap).await;
    assert!(with_the_cap(&msgs), "at a login beside it too");
    assert_eq!(bodies(&msgs).first(), Some(&body), "before all the others");
    as_many_as_fit(&msgs);

    let mut seq = 1;
    walk_until_within(&mut a, &mut seq, char_id, at(130.0), at(110.0), 2.0).await;
    let msgs = heard_until(&mut a, |m| gone_at(m).is_some()).await;
    assert!(gone_at(&msgs).is_some(), "and gone again a cell back");
}
