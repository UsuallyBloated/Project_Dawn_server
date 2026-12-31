//! One modified client doing its worst, and everybody else's game going on.
//!
//! What a player has been sent and has not yet said has arrived is kept by the
//! network library, 64 KiB of it at the most: past that it cuts the player off.
//! Until 2026-12-31 everything a client had sent was carried out in one tick,
//! and each of the floods here, one burst of a second or less, ended the game
//! of everybody who stood by. The server's side is `world/budgets.rs`,
//! `tick/intake.rs` and `handlers::show`.

use crate::common::*;
use protocol::world::{ChatChannel, Coins};
use std::iter::repeat_with;

const VEST: &str = "res://data/loot/items/iron_chain_vest.tres";
const SHIRT: &str = "res://data/loot/items/ragged_shirt.tres";
const SWORD: &str = "res://data/loot/items/rusty_short_sword.tres";

/// Somebody with a modified client and somebody standing beside them, each
/// with one of `things` in each of their first slots.
async fn flooder_and_witness(
    h: &Harness,
    flooders: &[&str],
    witnesss: &[&str],
) -> (WorldClient, i64, WorldClient, i64) {
    let mut both = Vec::new();
    for (user, name, things) in [
        ("flooder", "Flooder", flooders),
        ("witness", "Witness", witnesss),
    ] {
        let (session, char_id, token) =
            provision_client(&h.auth_url, user, name, "Human", "Warrior").await;
        for (slot, path) in (0..).zip(things) {
            give_char_item(&h.db_url, char_id, "base", slot, path, 1).await;
        }
        both.push((WorldClient::start(token, &session, char_id).await, char_id));
    }
    let (mut witness, witness_id) = both.pop().unwrap();
    let (mut flooder, flooder_id) = both.pop().unwrap();
    pump_both_for(&mut flooder, &mut witness, Duration::from_millis(300)).await;
    (flooder, flooder_id, witness, witness_id)
}

/// Sends `flood` as fast as the sender's own channel takes it, while the
/// witness's link stands still; then both play on for a second.
async fn pour(
    flooder: &mut WorldClient,
    flood: impl Iterator<Item = ClientWorldMsg>,
    witness: &mut WorldClient,
) {
    let mut flood = flood
        .map(|m| bincode::serde::encode_to_vec(&m, bincode_cfg()).expect("encode"))
        .peekable();
    let began = Instant::now();
    while flood.peek().is_some()
        && !flooder.client.is_disconnected()
        && began.elapsed() < Duration::from_secs(4)
    {
        while let Some(bytes) = flood
            .next_if(|b| flooder.client.channel_available_memory(CHANNEL_SYSTEM) > b.len() + 1024)
        {
            flooder.client.send_message(CHANNEL_SYSTEM, bytes);
        }
        tick_one(&mut flooder.client, &mut flooder.transport);
        next_tick().await;
    }
    let after = Instant::now();
    while after.elapsed() < Duration::from_secs(1) {
        if !flooder.client.is_disconnected() {
            tick_one(&mut flooder.client, &mut flooder.transport);
        }
        tick_one(&mut witness.client, &mut witness.transport);
        next_tick().await;
    }
}

/// Five letters from the sender, thirteen to everybody who sees the caster:
/// five thousand of them were enough.
#[tokio::test]
async fn a_flood_of_cast_cancels_cuts_nobody_off() {
    let h = start_both().await;
    let (mut flooder, _, mut witness, _) = flooder_and_witness(&h, &[], &[]).await;
    let cancels = repeat_with(|| ClientWorldMsg::CastFailBroadcast {
        reason: String::new(),
    });
    pour(&mut flooder, cancels.take(20_000), &mut witness).await;
    still_answered(&h, &mut witness, "a flood of cast cancels").await;
}

/// A quit and a login take a third of a second, and were a fresh set of budgets: sixty lines
/// a second to everybody from one modified client, where two are allowed (found by a review,
/// 2026-12-31).
#[tokio::test]
async fn a_quit_and_a_login_are_no_fresh_budget() {
    let h = start_both().await;
    let mut accounts = Vec::new();
    for (user, name) in [("relogger", "Relogger"), ("hearer", "Hearer")] {
        accounts.push(provision_client(&h.auth_url, user, name, "Human", "Warrior").await);
    }
    let (w_session, w_id, w_token) = accounts.pop().expect("two");
    let (f_session, f_id, f_token) = accounts.pop().expect("two");
    let mut witness = WorldClient::start(w_token, &w_session, w_id).await;
    let mut heard = Vec::new();
    let mut token = f_token;
    let (mut began, mut most) = (Instant::now(), 0.0);
    for login in 0..2 {
        let mut flooder = WorldClient::start(token, &f_session, f_id).await;
        if login == 0 {
            began = Instant::now();
        }
        for _ in 0..30 {
            flooder.send_say("again");
        }
        pump_both_for(&mut flooder, &mut witness, Duration::from_millis(400)).await;
        flooder.send_disconnect();
        for _ in 0..4 {
            tick_one(&mut flooder.client, &mut flooder.transport);
            next_tick().await;
        }
        let said = witness.collect_for(Duration::from_millis(300)).await;
        let of_theirs = |m: &&ServerWorldMsg| is_line(m, "again");
        heard.push(said.iter().filter(of_theirs).count());
        most = 20.0 + 2.0 * began.elapsed().as_secs_f32() + 1.0;
        token = request_world_token(&h.auth_url, &f_session, f_id).await;
    }
    assert!(heard[0] >= 20, "a handful at once is heard: {heard:?}");
    let all = heard.iter().sum::<usize>();
    assert!((all as f32) <= most, "{heard:?}, and {most} are allowed");
}

/// The longest lines there are, one after another without end. Whoever sends
/// faster than the world listens fills what the library keeps of theirs, and
/// is the one it cuts off.
#[tokio::test]
async fn a_flood_of_long_lines_ends_with_the_one_who_sends_it() {
    let h = start_both().await;
    let (mut flooder, _, mut witness, _) = flooder_and_witness(&h, &[], &[]).await;
    let line = "\u{1F600}".repeat(250);
    let lines = repeat_with(|| ClientWorldMsg::Chat {
        channel: ChatChannel::Ooc,
        text: line.clone(),
        target_name: None,
    });
    pour(&mut flooder, lines.take(400), &mut witness).await;
    still_answered(&h, &mut witness, "a flood of long lines").await;
    assert!(
        flooder.client.is_disconnected(),
        "four hundred thousand bytes at once, and its sender plays on"
    );
}

/// Two letters from a group's leader, the whole group's roster to everybody
/// in it.
#[tokio::test]
async fn a_loot_mode_set_without_end_cuts_nobody_off() {
    let h = start_both().await;
    let (mut flooder, flooder_id, mut witness, _) = flooder_and_witness(&h, &[], &[]).await;
    flooder.send_group_invite("Witness");
    pump_both_for(&mut flooder, &mut witness, Duration::from_millis(300)).await;
    witness.send_group_accept(flooder_id as u64);
    let grouped = witness
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::GroupRoster { members, .. } if members.len() == 2),
        )
        .await;
    assert!(grouped.is_some(), "the two are a group");

    let mut mode = 0;
    let modes = repeat_with(|| {
        mode ^= 1;
        ClientWorldMsg::SetGroupLootMode { mode }
    });
    pour(&mut flooder, modes.take(20_000), &mut witness).await;
    still_answered(&h, &mut witness, "a loot mode set without end").await;
}

/// A group is told of what changed in it, once, and of nothing else: not of a
/// mode set to what it is, nor of a lead handed to the one who has it.
#[tokio::test]
async fn a_group_is_told_of_what_changed_and_of_nothing_else() {
    let h = start_both().await;
    let (mut leader, leader_id, mut member, member_id) = flooder_and_witness(&h, &[], &[]).await;
    leader.send_group_invite("Witness");
    pump_both_for(&mut leader, &mut member, Duration::from_millis(300)).await;
    member.send_group_accept(leader_id as u64);
    pump_both_for(&mut leader, &mut member, Duration::from_millis(500)).await;
    member.collect_for(Duration::from_millis(200)).await;

    let lead = |to: i64| ClientWorldMsg::PassLeadership {
        new_leader: to as u64,
    };
    let mode = |mode: u8| ClientWorldMsg::SetGroupLootMode { mode };
    for (what, sent, rosters) in [
        ("another mode", vec![mode(1)], 1),
        ("the mode it is", vec![mode(1), mode(1)], 0),
        ("one and back", vec![mode(0), mode(1), mode(0)], 1),
        ("the lead to its leader", vec![lead(leader_id); 3], 0),
        ("the lead to the other", vec![lead(member_id)], 1),
    ] {
        for msg in sent {
            send_msg(&mut leader.client, CHANNEL_SYSTEM, &msg);
        }
        pump_both_for(&mut leader, &mut member, Duration::from_millis(300)).await;
        let told = member.collect_for(Duration::from_millis(200)).await;
        let of_the_group = |m: &&ServerWorldMsg| matches!(m, ServerWorldMsg::GroupRoster { .. });
        assert_eq!(told.iter().filter(of_the_group).count(), rosters, "{what}");
    }
}

/// The window shows both offers whole, to both, whenever one of them changes.
#[tokio::test]
async fn an_offer_changed_without_end_cuts_nobody_off() {
    let h = start_both().await;
    let (mut flooder, _, mut witness, witness_id) = flooder_and_witness(&h, &[], &[]).await;
    flooder.send_trade_request(witness_id as u64);
    pump_both_for(&mut flooder, &mut witness, Duration::from_millis(200)).await;
    let opened = witness
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::TradeOpened { .. })
        })
        .await;
    assert!(opened.is_some(), "the trade is open");

    let offers = repeat_with(|| ClientWorldMsg::TradeOfferCoins { coins: Coins::ZERO });
    pour(&mut flooder, offers.take(9_000), &mut witness).await;
    still_answered(&h, &mut witness, "an offer changed without end").await;
}

/// However many edits come at once, one picture of what they came to.
#[tokio::test]
async fn ten_edits_at_once_are_shown_as_one() {
    let h = start_both().await;
    let (mut a, _, mut b, b_id) = flooder_and_witness(&h, &[SWORD], &[]).await;
    a.send_trade_request(b_id as u64);
    pump_both_for(&mut a, &mut b, Duration::from_millis(300)).await;
    b.collect_for(Duration::from_millis(200)).await;
    for _ in 0..5 {
        a.send_trade_offer_item(0, "base", 0);
        let back = ClientWorldMsg::TradeRetrieveItem { window_slot: 0 };
        send_msg(&mut a.client, CHANNEL_SYSTEM, &back);
    }
    a.send_trade_offer_item(0, "base", 0);
    pump_both_for(&mut a, &mut b, Duration::from_millis(400)).await;
    let pictures: Vec<String> = b
        .collect_for(Duration::from_millis(200))
        .await
        .into_iter()
        .filter_map(|m| match m {
            ServerWorldMsg::TradeOfferUpdate {
                mine: false, slots, ..
            } => Some(slots[0].0.clone()),
            _ => None,
        })
        .collect();
    // Two, if a tick fell in the middle of them.
    assert!((1..=2).contains(&pictures.len()), "{pictures:?}");
    assert_eq!(pictures.last().map(String::as_str), Some(SWORD));
}

/// A vest that makes its wearer hardier and a shirt that does not, each put on
/// over the other: everybody in the world is told how hardy they are now.
#[tokio::test]
async fn two_things_worn_by_turns_without_end_cut_nobody_off() {
    let h = start_both().await;
    let (mut flooder, _, mut witness, _) = flooder_and_witness(&h, &[VEST, SHIRT], &[]).await;
    flooder.send_equip_item("base", 1, 3);
    let worn = next_equip_delta(&mut flooder, 3, Duration::from_secs(3)).await;
    assert_eq!(worn.flatten().as_deref(), Some(SHIRT));
    let changes = repeat_with(|| ClientWorldMsg::EquipItem {
        src_location: "base".into(),
        src_slot: 0,
        equip_slot: 3,
    });
    pour(&mut flooder, changes.take(7_000), &mut witness).await;
    still_answered(&h, &mut witness, "two things worn by turns").await;
}

/// Hands too full to take a thing, in a bag on the ground: what is in it is
/// shown to everybody who sees it.
#[tokio::test]
async fn a_bag_nothing_is_taken_from_is_not_shown_again() {
    let h = start_both().await;
    let (mut flooder, _, mut witness, _) = flooder_and_witness(&h, &[SWORD; 8], &[VEST]).await;
    witness.send_drop_item("base", 0, 1);
    pump_both_for(&mut flooder, &mut witness, Duration::from_millis(200)).await;
    let is_bag = |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::LootBagSpawn { .. });
    let dropped = flooder
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), is_bag)
        .await;
    let Some(ServerWorldMsg::LootBagSpawn { bag_id, .. }) = dropped else {
        panic!("the vest lies on the ground: {dropped:?}");
    };
    assert!(
        witness
            .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), is_bag)
            .await
            .is_some(),
        "and the one who dropped it sees it there"
    );

    let hands = repeat_with(|| ClientWorldMsg::LootAll { bag_id });
    pour(&mut flooder, hands.take(6_000), &mut witness).await;
    let seen = witness.collect_for(Duration::from_millis(300)).await;
    still_answered(&h, &mut witness, "hands in a bag that take nothing").await;
    assert!(
        !seen.iter().any(is_bag),
        "nothing was taken, and it was shown again"
    );
    // And the one with the full hands is told why nothing came of it.
    let told = flooder
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::LootRejected { reason } if reason == "Your bags are full.")
        })
        .await;
    assert!(told.is_some());
}

/// What is more than one tick carries out waits its turn, and none of it is
/// lost or out of its place: a stack moved on a slot, a hundred times at once.
#[tokio::test]
async fn a_hundred_moves_sent_at_once_are_all_made_in_their_order() {
    let h = start_both().await;
    let (mut mover, _, _witness, _) = flooder_and_witness(&h, &[SWORD], &[]).await;
    const MOVES: u32 = 100;
    for i in 0..MOVES {
        mover.send_move_item("base", i % 8, "base", (i + 1) % 8);
    }
    let mut at = Vec::new();
    while at.len() < MOVES as usize {
        let next = mover
            .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
                matches!(
                    m,
                    ServerWorldMsg::InventoryDelta {
                        item_path: Some(_),
                        ..
                    }
                )
            })
            .await;
        let Some(ServerWorldMsg::InventoryDelta { slot, .. }) = next else {
            panic!("{} of {MOVES} moves were made", at.len());
        };
        at.push(slot);
    }
    let in_order: Vec<u32> = (1..=MOVES).map(|i| i % 8).collect();
    assert_eq!(at, in_order);
}

/// Somebody whose link stands still has a quarter of what their channel holds said to them and
/// no more. Whoever tells them something past that hears that it was not heard, each time, and
/// can tell them again when they are back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_that_was_not_heard_comes_back_to_its_sender() {
    tokio::join!(
        lines_without_end_to_one_of_them(ChatChannel::Tell),
        lines_without_end_to_one_of_them(ChatChannel::Group),
    );
}

async fn lines_without_end_to_one_of_them(channel: ChatChannel) {
    const TOLD: usize = 19;
    let h = start_both().await;
    let (mut teller, teller_id, mut witness, _) = flooder_and_witness(&h, &[], &[]).await;
    if channel == ChatChannel::Group {
        teller.send_group_invite("Witness");
        pump_both_for(&mut teller, &mut witness, Duration::from_millis(200)).await;
        witness.send_group_accept(teller_id as u64);
        pump_both_for(&mut teller, &mut witness, Duration::from_millis(200)).await;
    }
    let tell = |teller: &mut WorldClient, text: &str| {
        let msg = ClientWorldMsg::Chat {
            channel,
            text: text.into(),
            target_name: (channel == ChatChannel::Tell).then(|| "Witness".into()),
        };
        send_msg(&mut teller.client, CHANNEL_SYSTEM, &msg);
    };
    let longest = "\u{1F600}".repeat(250);
    for _ in 0..TOLD {
        tell(&mut teller, &longest);
    }
    let answers = teller.collect_for(Duration::from_secs(1)).await;
    let missed = "Witness did not hear that. Try again in a moment.";
    let missed = answers.iter().filter(|m| is_line(m, missed)).count();
    let got = witness.collect_for(Duration::from_secs(1)).await;
    let heard = got.iter().filter(|m| is_line(m, &longest)).count();
    assert!(
        heard > 10 && missed > 0 && heard + missed == TOLD,
        "{channel:?}: {heard} heard, {missed} came back"
    );

    tell(&mut teller, "are you there?");
    let there = |m: &ServerWorldMsg| is_line(m, "are you there?");
    let heard = wait_on_a_pumping_b(&mut witness, &mut teller, Duration::from_secs(3), there).await;
    assert!(heard.is_some(), "{channel:?}: back again, and told");
}
