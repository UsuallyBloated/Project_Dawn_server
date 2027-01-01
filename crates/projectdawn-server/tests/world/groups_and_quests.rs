//! Groups, quests and factions: XP shares and their range, quest turn-ins, and
//! faction hits.

use crate::common::*;

/// Spell batch step 1: the group share range is 200 m. A group-mate 150 m
/// from the kill gets an XP share. On the previous code (30 m) B got nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_xp_share_reaches_a_group_mate_150_m_away() {
    let h = start_both().await;
    let (mut a, mut b, dummy, _b_id) =
        grouped_pair_with_dummy(&h, "sharer150", "mate150", 150.0).await;
    a.send_cast_spell("Smite", Some(dummy));
    // `amount > 0`: the server also seeds each client's xp state on entering
    // the world as an XpGained of 0, which is not a share.
    let a_gain = a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0),
        )
        .await;
    assert!(a_gain.is_some(), "the killer is paid");
    let b_gain = b
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0),
        )
        .await;
    assert!(b_gain.is_some(), "a group-mate 150 m away shares the kill");
}

/// Spell batch step 1: the group share range is 200 m, not more. A group-mate
/// 250 m from the kill gets nothing, the killer the full amount.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_xp_share_stops_past_200_m() {
    let h = start_both().await;
    let (mut a, mut b, dummy, _b_id) =
        grouped_pair_with_dummy(&h, "sharer250", "mate250", 250.0).await;
    a.send_cast_spell("Smite", Some(dummy));
    let a_gain = a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0),
        )
        .await;
    assert!(a_gain.is_some(), "the killer is paid");
    let b_gain = b
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(2),
            |m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0),
        )
        .await;
    assert!(b_gain.is_none(), "a group-mate 250 m away shares nothing");
}

/// Ledger item 4 (user call D2): a caster may bind a GROUP MEMBER only while
/// that member stands in a safe area. B, grouped and 15 m outside Coldrun's (its
/// eastern edge is at x = -702 on this line), is refused; C, grouped and inside
/// it, is bound where they stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_member_is_bound_only_in_a_safe_area() {
    let h = start_both().await;
    let (a_session, a_char_id, a_token) =
        provision_client(&h.auth_url, "binder", "Bindra", "Human", "Cleric").await;
    let (b_session, b_char_id, b_token) =
        provision_client(&h.auth_url, "farbound", "Farwell", "Human", "Warrior").await;
    let (c_session, c_char_id, c_token) =
        provision_client(&h.auth_url, "nearbound", "Nearby", "Human", "Warrior").await;
    // A stands at -700 (13 m from B and 14 m from C, so both are in a friendly
    // spell's reach), so a bind written from the CASTER's position would read
    // as -700 and one left at birth as 0: the DB check below tells all three
    // apart.
    set_char_pos(&h.db_url, a_char_id, -700.0, 730.0).await;
    set_char_pos(&h.db_url, b_char_id, -687.0, 730.0).await;
    set_char_pos(&h.db_url, c_char_id, -714.0, 730.0).await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let mut b = WorldClient::start(b_token, &b_session, b_char_id).await;
    let mut c = WorldClient::start(c_token, &c_session, c_char_id).await;
    for cl in [&mut a, &mut b, &mut c] {
        cl.pump_for(Duration::from_millis(300)).await;
    }
    a.send_group_invite("Farwell");
    a.pump_for(Duration::from_millis(300)).await;
    b.pump_for(Duration::from_millis(300)).await;
    b.send_group_accept(a_char_id as u64);
    a.send_group_invite("Nearby");
    a.pump_for(Duration::from_millis(300)).await;
    c.pump_for(Duration::from_millis(300)).await;
    c.send_group_accept(a_char_id as u64);
    for cl in [&mut a, &mut b, &mut c] {
        cl.pump_for(Duration::from_millis(400)).await;
    }

    a.send_cast_start("Bind Affinity", 3.0);
    pump_all_for(&mut [&mut a, &mut b, &mut c], Duration::from_millis(3_200)).await;
    a.send_cast_spell("Bind Affinity", Some(b_char_id as u64));
    let refused = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::CastFail { caster, reason }
                if *caster == a_char_id as u64 && reason.contains("safe place"))
        })
        .await;
    assert!(
        refused.is_some(),
        "a group member outside the safe area cannot be bound"
    );

    a.send_cast_start("Bind Affinity", 3.0);
    pump_all_for(&mut [&mut a, &mut b, &mut c], Duration::from_millis(3_200)).await;
    a.send_cast_spell("Bind Affinity", Some(c_char_id as u64));
    // A send only queues; the caster's transport has to be serviced for the
    // message to leave before another seat is watched for the answer.
    a.pump_for(Duration::from_millis(300)).await;
    let bound = c
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text.contains("bound")),
        )
        .await;
    assert!(
        bound.is_some(),
        "a group member in the safe area is bound where they stand"
    );

    // The bind written is C's OWN position, persisted; B's was never touched.
    pump_all_for(&mut [&mut a, &mut b, &mut c], Duration::from_millis(600)).await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    let c_bind = db::load_character(&pool, c_char_id)
        .await
        .expect("load C")
        .bind
        .expect("C is bound")
        .pos;
    assert!(
        (c_bind.0 + 714.0).abs() < 0.5 && (c_bind.2 - 730.0).abs() < 0.5,
        "C is bound where C stood (-714, 730), not at the caster (-700, 730) or the spawn: got {c_bind:?}"
    );
    let b_bind = db::load_character(&pool, b_char_id)
        .await
        .expect("load B")
        .bind
        .expect("B is bound from birth")
        .pos;
    assert!(
        b_bind.0.abs() < 0.5 && b_bind.2.abs() < 0.5,
        "the refused bind left B at the birth bind: got {b_bind:?}"
    );
}

/// Factions, EQ's rule: a kill's hits go to every player on the mob's hate
/// list, not only the killer, and the killer's alignment moves by the victim's
/// tier. A GM Cleric spawns a Gnoll Raider (the camp's faction and tier:
/// gnoll_raiders, bad; level 3, so a 7-point hit), a plain Cleric Smites it
/// once (on the hate list, never the top damager), the GM finishes it. Both
/// lose 7 with the gnolls and gain 3.5 with the town and the Watch, with EQ's
/// lines; the GM's alignment goes from the Cleric's 400 to 408 (a bad kill's
/// +10 through the momentum rule) and the bystander's does not move. Both
/// were told their 400 on entering. Fails on the previous server, which sent
/// no FactionUpdate and no AlignmentUpdate at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_pays_faction_hits_to_the_hate_list_and_moves_alignment() {
    let h = start_both().await;
    let (gm_session, gm_char, _stale) =
        provision_client(&h.auth_url, "factgm", "Factgm", "Human", "Cleric").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "factgm", true)
        .await
        .expect("set is_gm");
    // Level 20 for the mana of several Smites; the class seed is still 400.
    set_char_level(&h.db_url, gm_char, 20).await;
    let gm_token = request_world_token(&h.auth_url, &gm_session, gm_char).await;
    let mut gm = WorldClient::start(gm_token, &gm_session, gm_char).await;
    let (b_session, b_char, b_token) =
        provision_client(&h.auth_url, "factby", "Factby", "Human", "Cleric").await;
    let mut b = WorldClient::start(b_token, &b_session, b_char).await;

    for (who, c) in [("the GM", &mut gm), ("the bystander", &mut b)] {
        let seed = c
            .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
                matches!(m, ServerWorldMsg::AlignmentUpdate { .. })
            })
            .await;
        assert!(
            matches!(seed, Some(ServerWorldMsg::AlignmentUpdate { score }) if (score - 400.0).abs() < 1e-3),
            "{who}: a Cleric is seeded at 400 and told so on entering, got {seed:?}"
        );
    }

    // 40 HP. The GM Smites three times first (21 at least), the bystander
    // once (7, or 14 on a crit), the GM finishes it: the GM is the top
    // damager whatever the crits, so the kill and its alignment are theirs.
    gm.send_dev_spawn("Gnoll Raider", 3, 40.0, 0, 0.0, 0.0);
    let mob = match gm
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, pos, .. } if mob_name == "Gnoll Raider" && pos.x.abs() < 6.0 && pos.z.abs() < 6.0)
        })
        .await
    {
        Some(ServerWorldMsg::EnemySpawn { id, .. }) => id,
        other => panic!("the gnoll spawns: {other:?}"),
    };
    let seen = b
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::EnemySpawn { id, .. } if *id == mob),
        )
        .await;
    assert!(seen.is_some(), "the bystander sees the gnoll");
    for i in 0..3 {
        gm.send_cast_spell("Smite", Some(mob));
        let hit = gm
            .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
                matches!(m, ServerWorldMsg::Hit { attacker, target, .. }
                    if *target == mob && *attacker == gm_char as u64)
            })
            .await;
        assert!(hit.is_some(), "the GM's Smite {i} lands");
        a_breath_for_two(&mut gm, &mut b).await;
    }
    b.send_cast_spell("Smite", Some(mob));
    let hit = b
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::Hit { attacker, target, .. }
                if *target == mob && *attacker == b_char as u64)
        })
        .await;
    assert!(
        hit.is_some(),
        "the bystander's Smite lands, which puts them on the hate list"
    );
    let mut died = None;
    for _ in 0..4 {
        gm.send_cast_spell("Smite", Some(mob));
        died = gm
            .wait_for(
                CHANNEL_SYSTEM,
                Duration::from_secs(3),
                |m| matches!(m, ServerWorldMsg::EntityDied { id } if *id == mob),
            )
            .await;
        if died.is_some() {
            break;
        }
        a_breath_for_two(&mut gm, &mut b).await;
    }
    assert!(died.is_some(), "the GM's Smites kill it");

    let gm_msgs = gm.collect_for(Duration::from_secs(2)).await;
    let b_msgs = b.collect_for(Duration::from_secs(2)).await;
    for (who, msgs) in [("the GM", &gm_msgs), ("the bystander", &b_msgs)] {
        assert_eq!(
            last_standing(msgs, "gnoll_raiders"),
            Some((-7.0, APPREHENSIVE)),
            "{who}: 4 + level 3 off the gnolls; got {:?}",
            faction_updates(msgs)
        );
        assert_eq!(
            last_standing(msgs, "greyveil_town"),
            Some((3.5, INDIFFERENT)),
            "{who}: half to the town"
        );
        assert_eq!(
            last_standing(msgs, "greyveil_watch"),
            Some((3.5, INDIFFERENT)),
            "{who}: half to the Watch"
        );
        let lines = system_lines(msgs);
        for want in [
            "Your faction standing with The Gnoll Raiders has gotten worse.",
            "Your faction standing with The Folk of Greyveil has gotten better.",
            "Your faction standing with The Greyveil Watch has gotten better.",
        ] {
            assert!(
                lines.iter().any(|l| l == want),
                "{who}: missing {want:?} in {lines:?}"
            );
        }
    }
    let gm_scores = alignment_scores(&gm_msgs);
    assert!(
        gm_scores.iter().any(|s| (s - 408.0).abs() < 1e-3),
        "the killer's alignment: 400 + 10 x (1 - 400/2000) = 408, got {gm_scores:?}"
    );
    assert!(
        alignment_scores(&b_msgs).is_empty(),
        "the bystander did not kill, so no alignment moves: {:?}",
        alignment_scores(&b_msgs)
    );
}

/// A quest turn-in pays its explicit hits and its alignment delta, and an
/// NPC whose faction has been pushed down refuses as EQ's did. A GM Cleric
/// takes wolf_threat, kills five Grey Wolves (wildlife: a 5-point hit to
/// wildlife alone, nothing to anyone else, alignment unmoved by a neutral
/// kill), turns in at Aldric: the Watch +25, the town +10, alignment 400 to
/// 416. Then the GM slider on the town's standing: at -50 (Apprehensive)
/// Brom has nothing to say (rat_infestation refused at accept) but still
/// sells; at -200 (Dubious) he will not deal; the -200 survives a relog; at
/// 0 he sells again. Fails on the previous server at the first FactionUpdate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quest_turn_in_pays_its_hits_and_a_shunned_npc_refuses() {
    const POTION_NAME: &str = "Minor Healing Potion";
    let h = start_both().await;
    let (session, char_id, _stale) =
        provision_client(&h.auth_url, "questfac", "Questfac", "Human", "Cleric").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "questfac", true)
        .await
        .expect("set is_gm");
    // Level 20 for the mana of five Smites; a purse for the merchant.
    set_char_level(&h.db_url, char_id, 20).await;
    sqlx::query("UPDATE characters SET copper = 100000 WHERE id = ?1")
        .bind(char_id)
        .execute(&pool)
        .await
        .expect("seed coin");
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    stand_beside(&h.db_url, char_id, "aldric").await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let _ = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::InventorySnapshot { .. })
        })
        .await
        .expect("in the world");

    a.send_accept_quest("wolf_threat");
    let here = beside("aldric");
    for i in 0..5 {
        a.send_dev_spawn("Grey Wolf", 1, 1.0, 0, 0.0, 0.0);
        let mob = match a
            .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
                matches!(m, ServerWorldMsg::EnemySpawn { mob_name, pos, .. } if mob_name == "Grey Wolf" && (pos.x - here.x).abs() < 6.0 && (pos.z - here.z).abs() < 6.0)
            })
            .await
        {
            Some(ServerWorldMsg::EnemySpawn { id, .. }) => id,
            other => panic!("wolf {i} spawns: {other:?}"),
        };
        a.send_cast_spell("Smite", Some(mob));
        let died = a
            .wait_for(
                CHANNEL_SYSTEM,
                Duration::from_secs(3),
                |m| matches!(m, ServerWorldMsg::EntityDied { id } if *id == mob),
            )
            .await;
        assert!(died.is_some(), "wolf {i} dies to one Smite");
        a_breath(&mut a).await;
    }
    // The five kills' own hits: wildlife alone, 5 a kill, and no alignment.
    let after_kills = a.collect_for(Duration::from_millis(500)).await;
    assert_eq!(
        last_standing(&after_kills, "wildlife"),
        Some((-25.0, APPREHENSIVE)),
        "five wolves at 4 + 1 each, and under zero is Apprehensive: {:?}",
        faction_updates(&after_kills)
    );
    assert!(
        faction_updates(&after_kills)
            .iter()
            .all(|(id, _, _)| id == "wildlife"),
        "wildlife has no enemies, so nobody else moves: {:?}",
        faction_updates(&after_kills)
    );

    a.send_complete_quest("wolf_threat");
    let msgs = a.collect_for(Duration::from_secs(2)).await;
    assert!(
        msgs.iter().any(|m| matches!(m, ServerWorldMsg::QuestCompleted { quest_id } if quest_id == "wolf_threat")),
        "the turn-in lands: {msgs:?}"
    );
    assert_eq!(
        last_standing(&msgs, "greyveil_watch"),
        Some((25.0, INDIFFERENT)),
        "{:?}",
        faction_updates(&msgs)
    );
    assert_eq!(
        last_standing(&msgs, "greyveil_town"),
        Some((10.0, INDIFFERENT))
    );
    let scores = alignment_scores(&msgs);
    assert!(
        scores.iter().any(|s| (s - 416.0).abs() < 1e-3),
        "400 + 20 x 0.8 from the quest, nothing from five neutral kills: {scores:?}"
    );

    // To the market, between Brom (the rat quest's giver) and Elara (who
    // sells the potion): a hundred metres from the Charter Gate, so the
    // character leaves and comes back there rather than walking it.
    a.send_disconnect();
    a.pump_for(Duration::from_millis(500)).await;
    drop(a);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let market = between("brom", "elara");
    set_char_pos(&h.db_url, char_id, market.x, market.z).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
        matches!(m, ServerWorldMsg::InventorySnapshot { .. })
    })
    .await
    .expect("back in the world on the market");
    // Apprehensive: the quest giver has nothing to say, the merchant still sells.
    a.send_dev_set_faction("greyveil_town", -50.0);
    // (The login's own snapshot told the standing as it was; the answer is
    // the update that follows.)
    let set = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::FactionUpdate { faction_id, standing, .. }
                if faction_id == "greyveil_town" && *standing != 10.0)
        })
        .await;
    assert!(
        matches!(set, Some(ServerWorldMsg::FactionUpdate { standing, level, .. }) if standing == -50.0 && level == APPREHENSIVE),
        "{set:?}"
    );
    a.send_accept_quest("rat_infestation");
    let rejected = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::QuestRejected { quest_id, .. } if quest_id == "rat_infestation")
        })
        .await;
    match rejected {
        Some(ServerWorldMsg::QuestRejected {
            reason, rollback, ..
        }) => {
            assert_eq!(reason, "Brom has nothing to say to you.");
            assert!(rollback, "an accept-phase refusal rolls the journal back");
        }
        other => panic!("Brom at Apprehensive refuses the quest: {other:?}"),
    }
    a.send_buy_item(0, POTION_NAME, 1);
    let bought = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::InventoryDelta { .. })
        })
        .await;
    assert!(bought.is_some(), "at Apprehensive the merchant still sells");

    // Dubious: he will not deal.
    a.send_dev_set_faction("greyveil_town", -200.0);
    let set = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::FactionUpdate { faction_id, standing, .. }
                if faction_id == "greyveil_town" && *standing == -200.0)
        })
        .await;
    assert!(
        matches!(set, Some(ServerWorldMsg::FactionUpdate { level, .. }) if level == DUBIOUS),
        "{set:?}"
    );
    a.send_buy_item(0, POTION_NAME, 1);
    let msgs = a.collect_for(Duration::from_millis(1500)).await;
    assert!(
        !msgs
            .iter()
            .any(|m| matches!(m, ServerWorldMsg::InventoryDelta { .. })),
        "at Dubious no sale: {msgs:?}"
    );
    let lines = system_lines(&msgs);
    assert!(
        lines.iter().any(|l| l == "Brom will not deal with you."),
        "the refusal names the merchant: {lines:?}"
    );

    // The standing persists: leave, come back, and the snapshot carries it.
    a.send_disconnect();
    a.pump_for(Duration::from_millis(500)).await;
    drop(a);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let snap = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::FactionUpdate { faction_id, .. } if faction_id == "greyveil_town")
        })
        .await;
    assert!(
        matches!(snap, Some(ServerWorldMsg::FactionUpdate { standing, .. }) if standing == -200.0),
        "the town's -200 survives a relog: {snap:?}"
    );
    a.send_dev_set_faction("greyveil_town", 0.0);
    let _ = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::FactionUpdate { faction_id, standing, .. }
                if faction_id == "greyveil_town" && *standing == 0.0)
        })
        .await
        .expect("back to Indifferent");
    a.send_buy_item(0, POTION_NAME, 1);
    let bought = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::InventoryDelta { .. })
        })
        .await;
    assert!(bought.is_some(), "Indifferent again, the merchant sells");
}

/// The exploit lens on the GM slider, and the consider line. A plain account's
/// DevSetFaction is a silent no-op (nothing moves, nothing is said: a reply
/// would be an oracle for dev commands). Consider answers for an NPC by id
/// with EQ's faction phrase, for a mob with the faction phrase and the level
/// phrase (a level 10 Gnoll Brute to a level 1 is red), and with one line for
/// anything else: an unknown id and a player id get the same words. The GM
/// at Kindly with the town is kindly considered by Brom.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_account_cannot_set_faction_and_a_consider_names_no_standing() {
    if std::env::var("PD_DEV_CMDS").as_deref() == Ok("1") {
        eprintln!("skipping: PD_DEV_CMDS=1 makes every connection dev");
        return;
    }
    let h = start_both().await;
    let (gm_session, gm_char, _stale) =
        provision_client(&h.auth_url, "congm", "Congm", "Human", "Warrior").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_gm(&pool, "congm", true)
        .await
        .expect("set is_gm");
    let gm_token = request_world_token(&h.auth_url, &gm_session, gm_char).await;
    let mut gm = WorldClient::start(gm_token, &gm_session, gm_char).await;
    let (p_session, p_char, p_token) =
        provision_client(&h.auth_url, "conplain", "Conplain", "Human", "Warrior").await;
    let mut plain = WorldClient::start(p_token, &p_session, p_char).await;
    let _ = plain
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::InventorySnapshot { .. })
        })
        .await
        .expect("in the world");

    plain.send_dev_set_faction("greyveil_town", 2000.0);
    let msgs = plain.collect_for(Duration::from_secs(1)).await;
    assert!(
        faction_updates(&msgs).is_empty(),
        "a plain account's slider moves nothing: {msgs:?}"
    );
    assert!(
        !system_lines(&msgs).iter().any(|l| l.contains("standing")),
        "and is told nothing: {:?}",
        system_lines(&msgs)
    );

    let con = |c: &mut WorldClient, npc: Option<&str>, target: Option<u64>| {
        c.send_consider(npc, target);
    };
    con(&mut plain, Some("brom"), None);
    let line = plain
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(2),
            |m| matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text.starts_with("Brom")),
        )
        .await;
    assert!(
        matches!(&line, Some(ServerWorldMsg::ChatMessage { text, .. }) if text == "Brom regards you indifferently."),
        "{line:?}"
    );
    for (what, npc, target) in [
        ("an unknown id", Some("nobody"), None),
        ("a player id", None, Some(gm_char as u64)),
    ] {
        con(&mut plain, npc, target);
        let line = plain
            .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
                matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text.contains("consider"))
            })
            .await;
        assert!(
            matches!(&line, Some(ServerWorldMsg::ChatMessage { text, .. }) if text == "You cannot consider that."),
            "{what}: {line:?}"
        );
    }

    gm.send_dev_spawn("Gnoll Brute", 10, 100.0, 0, 0.0, 0.0);
    let mob = match gm
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, pos, .. } if mob_name == "Gnoll Brute" && pos.x.abs() < 6.0 && pos.z.abs() < 6.0)
        })
        .await
    {
        Some(ServerWorldMsg::EnemySpawn { id, .. }) => id,
        other => panic!("the brute spawns: {other:?}"),
    };
    let _ = plain
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::EnemySpawn { id, .. } if *id == mob),
        )
        .await
        .expect("the plain account sees the brute");
    con(&mut plain, None, Some(mob));
    let line = plain
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text.starts_with("Gnoll Brute"))
        })
        .await;
    assert!(
        matches!(&line, Some(ServerWorldMsg::ChatMessage { text, .. })
            if text == "Gnoll Brute regards you indifferently. What would you like your tombstone to say?"),
        "{line:?}"
    );

    gm.send_dev_set_faction("greyveil_town", 600.0);
    let set = gm
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(2), |m| {
            matches!(m, ServerWorldMsg::FactionUpdate { faction_id, .. } if faction_id == "greyveil_town")
        })
        .await;
    assert!(
        matches!(set, Some(ServerWorldMsg::FactionUpdate { standing, level, .. }) if standing == 600.0 && level == KINDLY),
        "{set:?}"
    );
    con(&mut gm, Some("brom"), None);
    let line = gm
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(2),
            |m| matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text.starts_with("Brom")),
        )
        .await;
    assert!(
        matches!(&line, Some(ServerWorldMsg::ChatMessage { text, .. }) if text == "Brom kindly considers you."),
        "{line:?}"
    );
}

/// Group-mates see each other's level and class (user, 2026-11-17; PD_W0031).
/// The roster carries both from the moment the group forms; a member's level
/// change re-sends it to the group, on the way up (an XP grant) and on the way
/// down (a death's de-level), and reaches nobody outside the group: a player
/// standing beside them, ungrouped, learns neither. On the previous protocol
/// the roster carried ids and names only and was never re-sent on a level
/// change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_mates_see_each_others_level_and_class_both_ways() {
    let h = start_both().await;
    let (mut a, mut b, _dummy, b_id) =
        grouped_pair_with_dummy(&h, "lvlsharer", "lvlmate", 5.0).await;
    let a_id = a._char_id as u64;
    // An ungrouped player standing at the spawn beside them.
    let (c_session, c_char_id, c_token) =
        provision_client(&h.auth_url, "lvloutsider", "Outsider", "Human", "Rogue").await;
    let mut c = WorldClient::start(c_token, &c_session, c_char_id).await;
    c.pump_for(Duration::from_millis(300)).await;

    // The row a roster carries for `id`, as (level, class).
    fn row(m: &ServerWorldMsg, id: u64) -> Option<(u32, String)> {
        match m {
            ServerWorldMsg::GroupRoster { members, .. } => members
                .iter()
                .find(|r| r.id == id)
                .map(|r| (r.level, r.class.clone())),
            _ => None,
        }
    }

    // The roster that formed the group names both classes at level 1.
    let formed = b
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::GroupRoster { members, .. } if members.len() == 2),
        )
        .await
        .expect("B holds the roster that formed the group");
    assert_eq!(row(&formed, a_id), Some((1, "Cleric".to_string())));
    assert_eq!(row(&formed, b_id as u64), Some((1, "Warrior".to_string())));

    // A (a GM) takes exactly levels 1 to 5's XP plus one point: level 6 with
    // 1 xp into the band. B's roster must follow with A at 6.
    let to_six: i32 = (1..=5).map(char_data::xp_to_next_for).sum::<i32>() + 1;
    a.send_grant_quest_xp(to_six);
    a.pump_for(Duration::from_millis(300)).await;
    let up = b
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            row(m, a_id).is_some_and(|(lvl, _)| lvl == 6)
        })
        .await
        .expect("the partner's roster shows the level-up");
    assert_eq!(row(&up, a_id), Some((6, "Cleric".to_string())));
    assert_eq!(row(&up, b_id as u64), Some((1, "Warrior".to_string())));

    // A dies: 5% of level 6's band is far more than the 1 xp held, so A drops
    // to level 5, and B's roster must drop with it.
    a.send_death();
    a.pump_for(Duration::from_millis(300)).await;
    let down = b
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            row(m, a_id).is_some_and(|(lvl, _)| lvl == 5)
        })
        .await
        .expect("the partner's roster shows the death's de-level");
    assert_eq!(row(&down, a_id), Some((5, "Cleric".to_string())));

    // The outsider heard none of it.
    let leaked = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(1), |m| {
            matches!(m, ServerWorldMsg::GroupRoster { .. })
        })
        .await;
    assert!(leaked.is_none(), "an ungrouped player is sent no roster");
}

/// Each group, loot and toggle command is confirmed by the server, to the
/// player who gave it, when it has been done. The client prints no success
/// line of its own (it used to say "Kicked X from the group." the moment the
/// command was typed, whoever X was), so these lines are the only word a
/// command that worked gets, and a command that did not work must not get one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_confirms_a_group_command_when_it_is_done() {
    let h = start_both().await;
    let (a_session, a_char_id, a_token) =
        provision_client(&h.auth_url, "cfmleader", "Leada", "Human", "Cleric").await;
    let (b_session, b_char_id, b_token) =
        provision_client(&h.auth_url, "cfmmate", "Matey", "Human", "Warrior").await;
    let mut a = WorldClient::start(a_token, &a_session, a_char_id).await;
    let mut b = WorldClient::start(b_token, &b_session, b_char_id).await;
    pump_both_for(&mut a, &mut b, Duration::from_millis(300)).await;

    /// Every system line `c` is sent up to `until` and just past it: a
    /// deadline poll for the line, then a short window for anything the
    /// server sent with it.
    async fn lines_through(c: &mut WorldClient, until: &str) -> Vec<String> {
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < deadline {
            let batch = system_lines(&collect_system(c, Duration::from_millis(100)).await);
            let hit = batch.iter().any(|l| l == until);
            seen.extend(batch);
            if hit {
                seen.extend(system_lines(
                    &collect_system(c, Duration::from_millis(200)).await,
                ));
                return seen;
            }
        }
        panic!("never told {until:?}; heard {seen:?}");
    }
    fn none_starts(lines: &[String], prefix: &str) -> bool {
        !lines.iter().any(|l| l.starts_with(prefix))
    }

    // The toggles, alone in the world: the toggler is told each time, and a
    // repeat that moves nothing still answers.
    a.send_pvp_toggle(true);
    lines_through(&mut a, "PvP override: on").await;
    a.send_pvp_toggle(false);
    lines_through(&mut a, "PvP override: off in 10 seconds").await;
    a.send_autosplit(false);
    lines_through(&mut a, "Auto-split loot: off").await;
    a.send_autosplit(false);
    lines_through(&mut a, "Auto-split loot: off").await;
    a.send_autosplit(true);
    lines_through(&mut a, "Auto-split loot: on").await;

    // An invitation to nobody is refused and confirms nothing.
    a.send_group_invite("Nobodyhere");
    let heard = lines_through(&mut a, "Nobodyhere isn't online.").await;
    assert!(
        none_starts(&heard, "You invite"),
        "an invitation that went nowhere is not confirmed: {heard:?}"
    );
    a.send_group_invite("Leada");
    let heard = lines_through(&mut a, "You cannot invite yourself.").await;
    assert!(none_starts(&heard, "You invite"), "{heard:?}");

    // A real one is confirmed under the invitee's own name, however it was typed.
    a.send_group_invite("matey");
    lines_through(&mut a, "You invite Matey to join your group.").await;
    b.pump_for(Duration::from_millis(300)).await;

    // Accepting: told on joining; a second accept has no invitation behind it.
    b.send_group_accept(a_char_id as u64);
    lines_through(&mut b, "You have joined the group.").await;
    a.pump_for(Duration::from_millis(200)).await;
    b.send_group_accept(a_char_id as u64);
    let heard = lines_through(&mut b, "That invitation is no longer open.").await;
    assert!(none_starts(&heard, "You have joined"), "{heard:?}");

    // The loot mode: the leader is told; a member's request sets nothing and
    // says nothing.
    a.send_set_loot_mode(1);
    lines_through(&mut a, "Loot mode set to Free-for-all.").await;
    a.send_set_loot_mode(0);
    lines_through(&mut a, "Loot mode set to Round Robin.").await;
    b.send_set_loot_mode(1);
    let heard = system_lines(&collect_system(&mut b, Duration::from_millis(500)).await);
    assert!(
        none_starts(&heard, "Loot mode set"),
        "a member cannot set the loot mode: {heard:?}"
    );
    a.pump_for(Duration::from_millis(200)).await;

    // Auto-split in a group: the toggler is told by the server, the other
    // member by the group notice, and nobody twice.
    b.send_autosplit(false);
    let heard = lines_through(&mut b, "Auto-split loot: off").await;
    assert_eq!(
        heard.iter().filter(|l| l.contains("uto-split")).count(),
        1,
        "the toggler is told once: {heard:?}"
    );
    let notice = a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::GroupNotice { text } if text == "Matey set auto-split off."),
        )
        .await;
    assert!(notice.is_some(), "the group-mate still gets the notice");

    // A kick that names nobody in the group is refused and confirms nothing;
    // a real one is confirmed under the member's own name.
    a.send_group_kick("Nobodyhere");
    let heard = lines_through(&mut a, "Nobodyhere isn't in your group.").await;
    assert!(
        !heard.iter().any(|l| l.contains("has been removed")),
        "a kick that removed nobody is not confirmed: {heard:?}"
    );
    b.pump_for(Duration::from_millis(200)).await;
    a.send_group_kick("matey");
    lines_through(&mut a, "Matey has been removed from the group.").await;
    b.pump_for(Duration::from_millis(300)).await;

    // Leaving: refused with no group to leave, confirmed when there is one.
    b.send_group_leave();
    let heard = lines_through(&mut b, "You aren't in a group.").await;
    assert!(none_starts(&heard, "You have left"), "{heard:?}");
    a.send_group_invite("Matey");
    lines_through(&mut a, "You invite Matey to join your group.").await;
    b.pump_for(Duration::from_millis(300)).await;
    b.send_group_accept(a_char_id as u64);
    lines_through(&mut b, "You have joined the group.").await;
    a.pump_for(Duration::from_millis(200)).await;
    b.send_group_leave();
    lines_through(&mut b, "You have left the group.").await;
}

/// A kill is the whole group's that made it, whether by a swing, a spell or a pet; and whose turn
/// it is, is settled before anybody goes. Who leaves the group, is put out of it or quits the
/// game takes nobody's share along: a killer had only to leave to have all of it (found by a
/// review, 2026-12-31).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_leaves_a_group_takes_nobodys_share_of_its_kills() {
    tokio::join!(
        three_kills_and_the_killer_goes("leaves", ["swing", "spell", "pet"]),
        three_kills_and_the_killer_goes("is put out", ["spell", "pet", "swing"]),
        three_kills_and_the_killer_goes("quits", ["pet", "swing", "spell"]),
    );
}

async fn three_kills_and_the_killer_goes(how: &str, by: [&str; 3]) {
    use protocol::world::pet_command::{ATTACK, GUARD};
    const MOB: &str = "Share Dummy";
    let h = start_both().await;
    let (mut killer, killer_id) = gm_at(&h, "killer", "Beast Master", 20, 0.0, 80.0).await;
    let (mut leader, leader_id) = player_at(&h, "leader", 1.5, 78.0).await;
    let (mut third, _) = player_at(&h, "third", -1.5, 78.0).await;
    for (name, joins) in [("killera", &mut killer), ("thirda", &mut third)] {
        leader.send_group_invite(name);
        leader.pump_for(Duration::from_millis(200)).await;
        joins.pump_for(Duration::from_millis(200)).await;
        joins.send_group_accept(leader_id as u64);
        let joined = |m: &ServerWorldMsg| is_line(m, "You have joined the group.");
        let joined = joins.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), joined);
        assert!(joined.await.is_some(), "{how}: {name} joins");
    }

    // Three kills that nobody reaches into.
    let mut bags = Vec::new();
    for way in by {
        killer.send_pet_command(GUARD, None);
        killer.send_dev_spawn(MOB, 1, 5.0, 0, 0.0, 0.0);
        let mob = killer
            .wait_for(
                CHANNEL_SYSTEM,
                Duration::from_secs(3),
                |m| matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == MOB),
            )
            .await;
        let Some(ServerWorldMsg::EnemySpawn { id: mob, .. }) = mob else {
            panic!("{how}: something to kill: {mob:?}");
        };
        let mut bag = None;
        for _ in 0..8 {
            match way {
                "swing" => killer.send_attack(mob, "", false, DamageType::Physical),
                "spell" => killer.send_cast_spell("Feral Shriek", Some(mob)),
                _ => killer.send_pet_command(ATTACK, Some(mob)),
            }
            let falls = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::LootBagSpawn { .. });
            bag = killer
                .wait_for(CHANNEL_SYSTEM, Duration::from_millis(1_800), falls)
                .await;
            pump_both_for(&mut leader, &mut third, Duration::from_millis(50)).await;
            if bag.is_some() {
                break;
            }
        }
        let Some(ServerWorldMsg::LootBagSpawn { bag_id, .. }) = bag else {
            panic!("{how}: a kill by {way} of {killer_id}'s leaves something");
        };
        bags.push(bag_id);
    }

    match how {
        "leaves" => killer.send_group_leave(),
        "is put out" => leader.send_group_kick("killera"),
        _ => killer.send_disconnect(),
    }
    let mut all = [&mut killer, &mut leader, &mut third];
    pump_all_for(&mut all, Duration::from_millis(400)).await;
    for seat in all.into_iter().skip(usize::from(how == "quits")) {
        seat.collect_for(Duration::from_millis(50)).await;
    }

    /// Whether `who` has what is in `bag`, or is told that it is another's turn.
    async fn takes(who: &mut WorldClient, bag: u64) -> bool {
        who.send_loot_all(bag);
        let answer = who
            .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
                matches!(
                    m,
                    ServerWorldMsg::CoinsUpdate { .. } | ServerWorldMsg::LootRejected { .. }
                )
            })
            .await;
        match answer {
            Some(ServerWorldMsg::CoinsUpdate { .. }) => true,
            Some(ServerWorldMsg::LootRejected { reason }) => {
                assert_eq!(reason, "Not your turn to loot.");
                false
            }
            other => panic!("an answer: {other:?}"),
        }
    }
    // By turns, in the order they fell and not in the order they are reached
    // into; and whoever has quit has none.
    let turns = match how {
        "quits" => ["leader", "third", "leader"],
        _ => ["leader", "killer", "third"],
    };
    for nth in [1, 0, 2] {
        let (bag, turn) = (bags[nth], turns[nth]);
        let mut seats = vec![("leader", &mut leader), ("third", &mut third)];
        if how != "quits" {
            seats.push(("killer", &mut killer));
        }
        // Everybody else tries first.
        seats.sort_by_key(|(name, _)| *name == turn);
        for (name, seat) in &mut seats {
            let theirs = *name == turn;
            assert_eq!(takes(seat, bag).await, theirs, "{how}: {name}, at {turn}'s");
        }
        // Its coin is split between all whose kill it was and who are there.
        seats.pop();
        for (name, seat) in seats {
            let share = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::CoinsUpdate { .. });
            let share = seat.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), share);
            assert!(share.await.is_some(), "{how}: {name}'s share of {turn}'s");
        }
    }
}

/// A kill goes to the group or the player that did the most to it, a group for all it did
/// between its members, and a blow counts for what it took off. Somebody who struck first and
/// waited had it with one big blow at the end, from two who had done more than they; and
/// whoever had done more than any one of their group had it by leaving in time (found by a
/// review, 2026-12-31).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kill_is_theirs_who_did_the_most_to_it() {
    tokio::join!(
        a_contested_kill("spell"),
        a_contested_kill("swing"),
        a_contested_kill("pet"),
    );
}

async fn a_contested_kill(last_blow: &str) {
    use protocol::world::pet_command::{ATTACK, GUARD};
    const MOB: &str = "Contested Dummy";
    /// The one's, and each of the two's.
    const ONES: (&str, i32) = ("Feral Shriek Rk. II", 30);
    const THEIRS: (&str, i32) = ("Arcane Burst Rk. II", 18);
    const AT_LAST: i32 = 4;
    let h = start_both().await;
    let (mut one, one_id) = gm_at(&h, "onea", "Beast Master", 40, 0.0, 80.0).await;
    let mut pair = Vec::new();
    for (user, x) in [("first", 1.5), ("second", -1.5)] {
        let (session, id, token) =
            provision_client(&h.auth_url, user, &format!("{user}a"), "Human", "Sorcerer").await;
        set_char_level(&h.db_url, id, 20).await;
        seed_position(&h.db_url, id, x, 78.0).await;
        pair.push((WorldClient::start(token, &session, id).await, id));
    }
    let (mut second, second_id) = pair.pop().expect("two");
    let (mut first, first_id) = pair.pop().expect("two");
    first.send_group_invite("seconda");
    first.pump_for(Duration::from_millis(200)).await;
    second.pump_for(Duration::from_millis(200)).await;
    second.send_group_accept(first_id as u64);
    let joined = |m: &ServerWorldMsg| is_line(m, "You have joined the group.");
    let joined = second.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), joined);
    assert!(joined.await.is_some(), "the two are a group");

    // The one takes off 30, each of the two 18, and the one the last 4: 34 to 36. A lucky spell
    // spoils the sum, and it is done again with another.
    for _ in 0..12 {
        one.send_pet_command(GUARD, None);
        pump_all_for(
            &mut [&mut one, &mut first, &mut second],
            Duration::from_millis(100),
        )
        .await;
        for seat in [&mut one, &mut first, &mut second] {
            seat.collect_for(Duration::from_millis(50)).await;
        }
        let whole = ONES.1 + THEIRS.1 * 2 + AT_LAST;
        one.send_dev_spawn(MOB, 1, whole as f32, 0, 0.0, 0.0);
        let spawned = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == MOB);
        let mob = one.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), spawned);
        let Some(ServerWorldMsg::EnemySpawn { id: mob, .. }) = mob.await else {
            panic!("{last_blow}: something to kill");
        };
        let began = Instant::now();
        let mut lucky = false;
        for (caster, id, (spell, does)) in [
            (&mut one, one_id, ONES),
            (&mut first, first_id, THEIRS),
            (&mut second, second_id, THEIRS),
        ] {
            caster.send_cast_spell(spell, Some(mob));
            let lands = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::Hit { attacker, .. } if *attacker == id as u64);
            let hit = caster.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), lands);
            let Some(ServerWorldMsg::Hit { amount, crit, .. }) = hit.await else {
                panic!("{last_blow}: {spell} lands");
            };
            lucky |= crit;
            assert!(crit || amount == does, "{spell}: {amount}");
        }
        // (The gem is ready again after six seconds.)
        let ready = Duration::from_millis(6_300);
        let died =
            |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::EntityDied { id } if *id == mob);
        let mut dead = None;
        for _ in 0..8 {
            if last_blow == "spell" || lucky {
                let left = ready.saturating_sub(began.elapsed());
                pump_all_for(&mut [&mut one, &mut first, &mut second], left).await;
            }
            if lucky {
                break;
            }
            match last_blow {
                "swing" => one.send_attack(mob, "", false, DamageType::Physical),
                "spell" => one.send_cast_spell(ONES.0, Some(mob)),
                _ => one.send_pet_command(ATTACK, Some(mob)),
            }
            let within = Duration::from_millis(1_800);
            dead = one.wait_for(CHANNEL_SYSTEM, within, died).await;
            if dead.is_some() {
                break;
            }
        }
        if lucky {
            continue;
        }
        assert!(dead.is_some(), "{last_blow}: it dies of it");

        let mut learned = Vec::new();
        for seat in [&mut one, &mut first, &mut second] {
            let heard = seat.collect_for(Duration::from_millis(300)).await;
            learned.push(
                heard
                    .iter()
                    .any(|m| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0)),
            );
        }
        assert_eq!(learned, [false, true, true], "{last_blow}");
        return;
    }
    panic!("{last_blow}: a lucky spell in every one of twelve");
}

/// Whoever did most to a creature and has quit the game when it falls has no part in it, and the
/// kill is theirs who are there. It was the one's who had gone: whoever finished it learned
/// nothing by it, and stood over a body that was not theirs until it was gone (found by a review,
/// 2026-12-31).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_is_theirs_who_are_there() {
    let h = start_both().await;
    let (mut most, most_id) = gm_at(&h, "mosta", "Cleric", 20, 0.0, 80.0).await;
    let (session, stays_id, token) =
        provision_client(&h.auth_url, "stays", "Stays", "Human", "Warrior").await;
    master_weapon_skill(&h.db_url, stays_id, "hand_to_hand").await;
    seed_position(&h.db_url, stays_id, 1.5, 77.5).await;
    let mut stays = WorldClient::start(token, &session, stays_id).await;
    const WHOLE: i32 = 31;
    most.send_dev_spawn("Halved Dummy", 1, WHOLE as f32, 0, 0.0, 0.0);
    let mob = most
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::EnemySpawn { mob_name, .. } if mob_name == "Halved Dummy")
        })
        .await;
    let Some(ServerWorldMsg::EnemySpawn { id: mob, .. }) = mob else {
        panic!("something to kill: {mob:?}");
    };
    // More than half of it, and gone.
    let mut dealt = 0;
    for _ in 0..6 {
        if dealt * 2 > WHOLE {
            break;
        }
        most.send_cast_spell("Smite", Some(mob));
        for m in most.collect_for(Duration::from_millis(3_100)).await {
            if let ServerWorldMsg::Hit {
                attacker, amount, ..
            } = m
            {
                dealt += i32::from(attacker == most_id as u64) * amount;
            }
        }
        stays.collect_for(Duration::from_millis(50)).await;
    }
    assert!(dealt * 2 > WHOLE && dealt < WHOLE, "{dealt} of {WHOLE}");
    most.send_disconnect();
    pump_all_for(&mut [&mut most, &mut stays], Duration::from_millis(400)).await;

    let mut heard = Vec::new();
    for _ in 0..12 {
        stays.send_attack(mob, "", false, DamageType::Physical);
        heard.extend(stays.collect_for(Duration::from_millis(1_750)).await);
        let falls = |m: &ServerWorldMsg| match m {
            ServerWorldMsg::LootBagSpawn { bag_id, .. } => Some(*bag_id),
            _ => None,
        };
        if let Some(bag) = heard.iter().find_map(falls) {
            stays.send_loot_all(bag);
            break;
        }
    }
    heard.extend(stays.collect_for(Duration::from_secs(1)).await);
    let learned =
        |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::XpGained { amount, .. } if *amount > 0);
    let refused = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::LootRejected { .. });
    let paid = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::CoinsUpdate { .. });
    let any = |of: &dyn Fn(&ServerWorldMsg) -> bool| heard.iter().any(of);
    assert!(any(&learned) && !any(&refused) && any(&paid), "{heard:?}");
}
