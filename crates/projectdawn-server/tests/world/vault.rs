//! The item vaults in the cursor grammar (PD_W0032; user, 2026-11-06 and 11-09):
//! a click on a vault cell lifts it into the hand or places the hand into it, by
//! the move, merge and swap law every pair of inventory slots follows, and a bag
//! rests in the vault with what it holds. Each test reads the database as well as
//! the wire: an item is in exactly one place after every move.

use crate::common::*;

const BREAD: &str = "res://data/loot/items/bread_loaf.tres"; // stacks to 20
const SWORD: &str = "res://data/loot/items/iron_short_sword.tres";
const POUCH: &str = "res://data/loot/items/small_pouch.tres"; // a 4-slot bag
const POTION: &str = "res://data/loot/items/minor_healing_potion.tres";
const SHIRT: &str = "res://data/loot/items/ragged_shirt.tres"; // NO DROP

/// A vault's rows as (bag_slot, slot, item path, count), in that order.
type VaultRows = Vec<(i64, i64, String, i64)>;

async fn personal_vault_rows(db_url: &str, char_id: i64) -> VaultRows {
    let pool = db::open(db_url).await.expect("open pool");
    sqlx::query_as(
        "SELECT bag_slot, slot, item_path, count FROM bank_items
         WHERE char_id = ?1 ORDER BY bag_slot, slot",
    )
    .bind(char_id)
    .fetch_all(&pool)
    .await
    .expect("vault rows")
}

async fn shared_vault_rows(db_url: &str, char_id: i64) -> VaultRows {
    let pool = db::open(db_url).await.expect("open pool");
    sqlx::query_as(
        "SELECT a.bag_slot, a.slot, a.item_path, a.count FROM account_bank_items a
         JOIN characters c ON c.account_id = a.account_id
         WHERE c.id = ?1 ORDER BY a.bag_slot, a.slot",
    )
    .bind(char_id)
    .fetch_all(&pool)
    .await
    .expect("shared vault rows")
}

/// A character's inventory rows as (location, slot, item path, count).
async fn inventory_rows(db_url: &str, char_id: i64) -> Vec<(String, i64, String, i64)> {
    let pool = db::open(db_url).await.expect("open pool");
    sqlx::query_as(
        "SELECT location, slot, item_path, count FROM character_items
         WHERE char_id = ?1 ORDER BY location, slot",
    )
    .bind(char_id)
    .fetch_all(&pool)
    .await
    .expect("inventory rows")
}

/// The personal vault's rows once they are `want`, read every 50 ms for up
/// to five seconds, then whatever is there. A save lands with a database
/// write the test is never told about (the logout flush, an immediate save),
/// and a fixed wait read the table too early once under the whole suite's
/// load (the ledger read, 2026-11-10). Each test polls its first read after
/// the write; the stores are written in one transaction, so the rest follow.
async fn personal_vault_rows_when(db_url: &str, char_id: i64, want: &VaultRows) -> VaultRows {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rows = personal_vault_rows(db_url, char_id).await;
        if rows == *want || Instant::now() >= deadline {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn seed_vault_row(
    db_url: &str,
    char_id: i64,
    bag_slot: i64,
    slot: i64,
    path: &str,
    count: i64,
) {
    let pool = db::open(db_url).await.expect("open pool");
    sqlx::query(
        "INSERT INTO bank_items (char_id, bag_slot, slot, item_path, count)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(char_id)
    .bind(bag_slot)
    .bind(slot)
    .bind(path)
    .bind(count)
    .execute(&pool)
    .await
    .expect("seed the vault");
}

/// The next delta for the hand: what the cursor holds now.
async fn hand(a: &mut WorldClient, what: &str) -> Option<(String, u32)> {
    let msg = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::InventoryDelta { location, .. } if location == "cursor")
        })
        .await
        .unwrap_or_else(|| panic!("no delta for the hand: {what}"));
    let ServerWorldMsg::InventoryDelta {
        item_path, count, ..
    } = msg
    else {
        unreachable!()
    };
    item_path.map(|p| (p, count))
}

/// The next snapshot of one vault: (its own slots, what its bags hold).
async fn vault(
    a: &mut WorldClient,
    shared: bool,
    what: &str,
) -> (Vec<(u32, String, u32)>, Vec<(u32, u32, String, u32)>) {
    let msg = a
        .wait_for(
            CHANNEL_SYSTEM,
            Duration::from_secs(3),
            |m| matches!(m, ServerWorldMsg::BankItemSnapshot { shared: s, .. } if *s == shared),
        )
        .await
        .unwrap_or_else(|| panic!("no vault snapshot: {what}"));
    let ServerWorldMsg::BankItemSnapshot {
        entries,
        bag_entries,
        ..
    } = msg
    else {
        unreachable!()
    };
    (entries, bag_entries)
}

async fn refusal(a: &mut WorldClient, what: &str) -> String {
    let msg = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::BankRejected { .. })
        })
        .await
        .unwrap_or_else(|| panic!("no refusal: {what}"));
    let ServerWorldMsg::BankRejected { reason } = msg else {
        unreachable!()
    };
    reason
}

/// Wait out the login's seeds: the inventory, then both vaults (the shared
/// one is sent last), so the next vault snapshot read is an answer.
async fn enter(a: &mut WorldClient) {
    a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
        matches!(m, ServerWorldMsg::InventorySnapshot { .. })
    })
    .await
    .expect("the inventory seed");
    a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
        matches!(m, ServerWorldMsg::BankItemSnapshot { shared: true, .. })
    })
    .await
    .expect("the vault seeds");
}

async fn leave(mut a: WorldClient) {
    a.send_disconnect();
    a.pump_for(Duration::from_millis(500)).await;
    drop(a);
    tokio::time::sleep(Duration::from_millis(300)).await;
}

fn owned(rows: &[(u32, &str, u32)]) -> Vec<(u32, String, u32)> {
    rows.iter()
        .map(|(s, p, c)| (*s, p.to_string(), *c))
        .collect()
}

fn owned_inner(rows: &[(u32, u32, &str, u32)]) -> Vec<(u32, u32, String, u32)> {
    rows.iter()
        .map(|(v, s, p, c)| (*v, *s, p.to_string(), *c))
        .collect()
}

/// A click on a vault cell: an empty hand lifts, a held stack goes into an
/// empty cell, the same item merges up to its stack size (the rest staying
/// where it was, whichever way the click went), a different item swaps, and a
/// click on nothing is refused. The ledger carries every crossing and the
/// books balance. On the previous protocol none of it can be asked for: a
/// vault item reached the hand only through the bags.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_click_on_a_vault_cell_lifts_places_merges_and_swaps() {
    let h = start_both().await;
    let (session, char_id, token) =
        provision_client(&h.auth_url, "vaultclick", "Vaultclick", "Human", "Warrior").await;
    give_char_item(&h.db_url, char_id, "base", 0, BREAD, 3).await;
    give_char_item(&h.db_url, char_id, "base", 1, SWORD, 1).await;
    give_char_item(&h.db_url, char_id, "base", 2, BREAD, 19).await;
    set_char_pos(&h.db_url, char_id, 0.0, 0.0).await;
    seed_ledger_openings(&h.db_url).await;
    stand_beside(&h.db_url, char_id, "thalia").await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    enter(&mut a).await;

    // The quick deposit still works: 19 loaves into the first slot.
    a.send_bank_store_item("base", 2);
    let (slots, _) = vault(&mut a, false, "the quick deposit").await;
    assert_eq!(slots, owned(&[(0, BREAD, 19)]));

    // Three loaves in hand, clicked onto the 19: one fits, two stay in hand.
    a.send_move_item("base", 0, "cursor", 0);
    assert_eq!(hand(&mut a, "lift").await, Some((BREAD.to_string(), 3)));
    a.send_bank_move_item(false, 0, None, false);
    assert_eq!(
        hand(&mut a, "merge into the cell").await,
        Some((BREAD.to_string(), 2))
    );
    let (slots, _) = vault(&mut a, false, "merge into the cell").await;
    assert_eq!(slots, owned(&[(0, BREAD, 20)]));

    // The two into an empty cell.
    a.send_bank_move_item(false, 4, None, false);
    assert_eq!(hand(&mut a, "place").await, None);
    let (slots, _) = vault(&mut a, false, "place").await;
    assert_eq!(slots, owned(&[(0, BREAD, 20), (4, BREAD, 2)]));

    // The sword clicked onto those two: a swap.
    a.send_move_item("base", 1, "cursor", 0);
    assert_eq!(
        hand(&mut a, "lift the sword").await,
        Some((SWORD.to_string(), 1))
    );
    a.send_bank_move_item(false, 4, None, false);
    assert_eq!(hand(&mut a, "swap").await, Some((BREAD.to_string(), 2)));
    let (slots, _) = vault(&mut a, false, "swap").await;
    assert_eq!(slots, owned(&[(0, BREAD, 20), (4, SWORD, 1)]));

    // Lifting the 20 with two already in hand: 18 fit the hand, 2 stay.
    a.send_bank_move_item(false, 0, None, true);
    assert_eq!(
        hand(&mut a, "merge into the hand").await,
        Some((BREAD.to_string(), 20))
    );
    let (slots, _) = vault(&mut a, false, "merge into the hand").await;
    assert_eq!(slots, owned(&[(0, BREAD, 2), (4, SWORD, 1)]));

    // A click on a cell that is not as the client believed moves nothing and
    // says nothing (the second click of a double click lands on a cell the
    // first has emptied): the answer is the hand and the vault as they are.
    for (slot, inner, to_cursor, what) in [
        (9, None, true, "a lift from an empty cell"),
        (10, None, false, "past the vault's last slot"),
        (4, Some(0), false, "inside a bag that is not there"),
    ] {
        a.send_bank_move_item(false, slot, inner, to_cursor);
        let answers = collect_system(&mut a, Duration::from_millis(400)).await;
        assert!(
            !answers
                .iter()
                .any(|m| matches!(m, ServerWorldMsg::BankRejected { .. })),
            "{what} gets no refusal line: {answers:?}"
        );
        assert!(
            answers.iter().any(|m| matches!(m,
                ServerWorldMsg::InventoryDelta { location, item_path: Some(p), count: 20, .. }
                    if location == "cursor" && p == BREAD)),
            "{what} re-sends the hand"
        );
        assert!(
            answers.iter().any(|m| matches!(m,
                ServerWorldMsg::BankItemSnapshot { shared: false, entries, .. }
                    if *entries == owned(&[(0, BREAD, 2), (4, SWORD, 1)]))),
            "{what} re-sends the vault"
        );
    }
    leave(a).await;

    let rows = ledger_rows_at_least(&h.db_url, char_id, 6).await;
    let row = |action: &str, path: &str, count: i64| {
        (
            action.to_string(),
            Some(path.to_string()),
            count,
            0i64,
            0i64,
        )
    };
    assert_eq!(
        rows,
        vec![
            row("bank_in", BREAD, 19),
            row("bank_in", BREAD, 1),
            row("bank_in", BREAD, 2),
            row("bank_in", SWORD, 1),
            row("bank_out", BREAD, 2),
            row("bank_out", BREAD, 18),
        ],
        "one row for every stack that crossed, none for the refusals"
    );
    assert_eq!(
        personal_vault_rows(&h.db_url, char_id).await,
        vec![(-1, 0, BREAD.to_string(), 2), (-1, 4, SWORD.to_string(), 1)]
    );
    assert_eq!(
        inventory_rows(&h.db_url, char_id).await,
        vec![("cursor".to_string(), 0, BREAD.to_string(), 20)]
    );
    assert!(
        ledger_mismatches(&h.db_url).await.is_empty(),
        "the books balance"
    );
}

/// A bag goes into the vault with what it holds and comes back whole (user,
/// 2026-11-09: a banked bag's slots are the vault's extra room). Its inner
/// slots take clicks and quick transfers like the vault's own, the bag itself
/// leaves only by hand, and all of it survives a relog. On the previous
/// server a bag was refused by the vault from anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bag_is_banked_with_what_it_holds_and_comes_back_whole() {
    let h = start_both().await;
    let (session, char_id, token) =
        provision_client(&h.auth_url, "vaultbag", "Vaultbag", "Human", "Warrior").await;
    give_char_item(&h.db_url, char_id, "base", 0, BREAD, 5).await;
    give_char_item(&h.db_url, char_id, "base", 1, POUCH, 1).await;
    give_char_item(&h.db_url, char_id, "bag_1", 0, POTION, 2).await;
    give_char_item(&h.db_url, char_id, "bag_1", 3, BREAD, 4).await;
    give_char_item(&h.db_url, char_id, "base", 5, POUCH, 1).await;
    set_char_pos(&h.db_url, char_id, 0.0, 0.0).await;
    seed_ledger_openings(&h.db_url).await;
    stand_beside(&h.db_url, char_id, "thalia").await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    enter(&mut a).await;

    // The pouch in hand, then into vault slot 2: its contents go with it.
    a.send_move_item("base", 1, "cursor", 0);
    assert_eq!(
        hand(&mut a, "lift the pouch").await,
        Some((POUCH.to_string(), 1))
    );
    a.send_bank_move_item(false, 2, None, false);
    assert_eq!(hand(&mut a, "bank the pouch").await, None);
    let (slots, inner) = vault(&mut a, false, "bank the pouch").await;
    assert_eq!(slots, owned(&[(2, POUCH, 1)]));
    assert_eq!(inner, owned_inner(&[(2, 0, POTION, 2), (2, 3, BREAD, 4)]));

    // The quick deposit tops up the loaves inside the banked pouch: its slots
    // are the vault's room.
    a.send_bank_store_item("base", 0);
    let (_, inner) = vault(&mut a, false, "deposit into the pouch").await;
    assert_eq!(inner, owned_inner(&[(2, 0, POTION, 2), (2, 3, BREAD, 9)]));

    // An inner slot takes clicks: the potions out, and into another slot.
    a.send_bank_move_item(false, 2, Some(0), true);
    assert_eq!(
        hand(&mut a, "lift from inside").await,
        Some((POTION.to_string(), 2))
    );
    let (_, inner) = vault(&mut a, false, "lift from inside").await;
    assert_eq!(inner, owned_inner(&[(2, 3, BREAD, 9)]));
    a.send_bank_move_item(false, 2, Some(1), false);
    assert_eq!(hand(&mut a, "place inside").await, None);
    let (_, inner) = vault(&mut a, false, "place inside").await;
    assert_eq!(inner, owned_inner(&[(2, 1, POTION, 2), (2, 3, BREAD, 9)]));

    // The quick withdraw reaches inside the pouch; the pouch itself is not a
    // stack to hand over.
    a.send_bank_withdraw_inner(2, 3);
    let back = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::InventoryDelta { location, item_path: Some(p), count: 9, .. }
                if location == "base" && p == BREAD)
        })
        .await;
    assert!(back.is_some(), "the nine loaves come back to the bags");
    let (_, inner) = vault(&mut a, false, "withdraw from inside").await;
    assert_eq!(inner, owned_inner(&[(2, 1, POTION, 2)]));
    a.send_bank_withdraw_item(2);
    assert_eq!(
        refusal(&mut a, "quick withdraw of the pouch").await,
        "Pick the bag up to take it out of the vault."
    );
    // Nor does a bag go inside a banked bag.
    a.send_move_item("base", 5, "cursor", 0);
    assert_eq!(
        hand(&mut a, "lift the second pouch").await,
        Some((POUCH.to_string(), 1))
    );
    a.send_bank_move_item(false, 2, Some(0), false);
    assert_eq!(
        refusal(&mut a, "a bag into a banked bag").await,
        "A bag cannot go inside a bag."
    );
    assert_eq!(
        hand(&mut a, "the second pouch stays in hand").await,
        Some((POUCH.to_string(), 1))
    );
    a.send_move_item("cursor", 0, "base", 5);
    a.pump_for(Duration::from_millis(200)).await;
    leave(a).await;

    let banked: VaultRows = vec![(-1, 2, POUCH.to_string(), 1), (2, 1, POTION.to_string(), 2)];
    assert_eq!(
        personal_vault_rows_when(&h.db_url, char_id, &banked).await,
        banked,
        "the pouch's row and its contents' row, under its slot"
    );
    assert_eq!(
        inventory_rows(&h.db_url, char_id).await,
        vec![
            ("base".to_string(), 0, BREAD.to_string(), 9),
            ("base".to_string(), 5, POUCH.to_string(), 1),
        ]
    );
    assert!(ledger_mismatches(&h.db_url).await.is_empty());

    // A relog: the vault is seeded with the pouch and what is inside it.
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    let (slots, inner) = vault(&mut a, false, "the seed at login").await;
    assert_eq!(slots, owned(&[(2, POUCH, 1)]));
    assert_eq!(inner, owned_inner(&[(2, 1, POTION, 2)]));

    // Out by hand: the pouch in hand, its potions under the held bag's key.
    a.send_bank_move_item(false, 2, None, true);
    assert_eq!(
        hand(&mut a, "lift the pouch out").await,
        Some((POUCH.to_string(), 1))
    );
    let held_inner = a
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::InventoryDelta { location, slot: 1, item_path: Some(p), count: 2 }
                if location == "bag_255" && p == POTION)
        })
        .await;
    assert!(held_inner.is_some(), "the potions ride in the held pouch");
    let (slots, inner) = vault(&mut a, false, "lift the pouch out").await;
    assert!(slots.is_empty() && inner.is_empty(), "nothing stays behind");
    a.send_move_item("cursor", 0, "base", 3);
    a.pump_for(Duration::from_millis(200)).await;
    leave(a).await;

    assert!(
        personal_vault_rows_when(&h.db_url, char_id, &Vec::new())
            .await
            .is_empty(),
        "nothing of the pouch stays in the vault"
    );
    assert_eq!(
        inventory_rows(&h.db_url, char_id).await,
        vec![
            ("bag_3".to_string(), 1, POTION.to_string(), 2),
            ("base".to_string(), 0, BREAD.to_string(), 9),
            ("base".to_string(), 3, POUCH.to_string(), 1),
            ("base".to_string(), 5, POUCH.to_string(), 1),
        ],
        "the pouch and its potions, each exactly once"
    );
    assert!(ledger_mismatches(&h.db_url).await.is_empty());
}

/// The shared vault is how items pass between an account's characters, so it
/// takes no NO DROP item: not loose, and not inside a bag (a bag is the one
/// new way in this build opens). The character's own vault takes both. Fails
/// with the contents check removed: the shirt rides the pouch into the shared
/// vault.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shared_vault_refuses_a_bag_carrying_no_drop() {
    let h = start_both().await;
    let (session, char_id, token) = provision_client(
        &h.auth_url,
        "vaultnodrop",
        "Vaultnodrop",
        "Human",
        "Warrior",
    )
    .await;
    give_char_item(&h.db_url, char_id, "base", 0, POUCH, 1).await;
    give_char_item(&h.db_url, char_id, "bag_0", 2, SHIRT, 1).await;
    set_char_pos(&h.db_url, char_id, 0.0, 0.0).await;
    seed_ledger_openings(&h.db_url).await;
    stand_beside(&h.db_url, char_id, "thalia").await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    enter(&mut a).await;

    a.send_move_item("base", 0, "cursor", 0);
    assert_eq!(
        hand(&mut a, "lift the pouch").await,
        Some((POUCH.to_string(), 1))
    );
    a.send_bank_move_item(true, 0, None, false);
    assert!(
        refusal(&mut a, "the pouch into the shared vault")
            .await
            .contains("NO DROP"),
        "refused for what it carries"
    );
    assert_eq!(
        hand(&mut a, "the pouch stays in hand").await,
        Some((POUCH.to_string(), 1))
    );
    let (slots, inner) = vault(&mut a, true, "the shared vault stays empty").await;
    assert!(slots.is_empty() && inner.is_empty());

    // Its own vault takes it, and the shirt comes out of the banked pouch
    // into the hand...
    a.send_bank_move_item(false, 0, None, false);
    assert_eq!(hand(&mut a, "into the own vault").await, None);
    let (_, inner) = vault(&mut a, false, "into the own vault").await;
    assert_eq!(inner, owned_inner(&[(0, 2, SHIRT, 1)]));
    a.send_bank_move_item(false, 0, Some(2), true);
    assert_eq!(
        hand(&mut a, "the shirt out").await,
        Some((SHIRT.to_string(), 1))
    );
    // ...but not loose into the shared vault either.
    a.send_bank_move_item(true, 1, None, false);
    assert!(refusal(&mut a, "the shirt into the shared vault")
        .await
        .contains("NO DROP"));
    a.send_move_item("cursor", 0, "base", 4);
    a.pump_for(Duration::from_millis(200)).await;
    leave(a).await;

    let own: VaultRows = vec![(-1, 0, POUCH.to_string(), 1)];
    assert_eq!(
        personal_vault_rows_when(&h.db_url, char_id, &own).await,
        own
    );
    assert!(
        shared_vault_rows(&h.db_url, char_id).await.is_empty(),
        "nothing reached the shared vault"
    );
    assert_eq!(
        inventory_rows(&h.db_url, char_id).await,
        vec![("base".to_string(), 4, SHIRT.to_string(), 1)]
    );
    assert!(ledger_mismatches(&h.db_url).await.is_empty());
}

/// The vault's clicks stand behind the banker gate and the dead gate like
/// every bank step: a click from out of the banker's reach moves nothing (the
/// death penalty's guard: no banking from the bottom of a dungeon), and a
/// dead character's click is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vault_click_needs_a_banker_in_reach_and_a_living_hand() {
    let h = start_both().await;
    // Far from the town's banker, a loaf in hand.
    let (session, far_id, token) =
        provision_client(&h.auth_url, "vaultfar", "Vaultfar", "Human", "Warrior").await;
    give_char_item(&h.db_url, far_id, "cursor", 0, BREAD, 3).await;
    seed_vault_row(&h.db_url, far_id, -1, 0, SWORD, 1).await;
    set_char_pos(&h.db_url, far_id, 100.0, 0.0).await;
    let mut a = WorldClient::start(token, &session, far_id).await;
    enter(&mut a).await;
    for to_cursor in [false, true] {
        a.send_bank_move_item(false, 0, None, to_cursor);
        assert_eq!(
            refusal(&mut a, "out of the banker's reach").await,
            "There is no banker near you."
        );
    }
    a.send_bank_withdraw_inner(0, 0);
    assert_eq!(
        refusal(&mut a, "out of the banker's reach").await,
        "There is no banker near you."
    );
    leave(a).await;
    assert_eq!(
        personal_vault_rows(&h.db_url, far_id).await,
        vec![(-1, 0, SWORD.to_string(), 1)]
    );
    assert_eq!(
        inventory_rows(&h.db_url, far_id).await,
        vec![("cursor".to_string(), 0, BREAD.to_string(), 3)]
    );

    // Beside the banker, but dead.
    let (session, dead_id, _) =
        provision_client(&h.auth_url, "vaultdead", "Vaultdead", "Human", "Warrior").await;
    seed_vault_row(&h.db_url, dead_id, -1, 0, SWORD, 1).await;
    set_char_pos(&h.db_url, dead_id, 0.0, 0.0).await;
    let token = gm_world_token(&h.auth_url, &h.db_url, "vaultdead", &session, dead_id).await;
    stand_beside(&h.db_url, dead_id, "thalia").await;
    let mut d = WorldClient::start(token, &session, dead_id).await;
    enter(&mut d).await;
    let cid = dead_id as u64;
    d.send_death();
    d.wait_for(
        CHANNEL_SYSTEM,
        Duration::from_secs(3),
        |m| matches!(m, ServerWorldMsg::HealthUpdate { id, hp, .. } if *id == cid && *hp <= 0.01),
    )
    .await
    .expect("dead");
    d.pump_for(Duration::from_millis(200)).await;
    d.send_bank_move_item(false, 0, None, true);
    let told = d
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::ChatMessage { text, .. } if text.contains("You cannot do that while dead."))
        })
        .await;
    assert!(told.is_some(), "the dead gate answers the click");
    leave(d).await;
    assert_eq!(
        personal_vault_rows(&h.db_url, dead_id).await,
        vec![(-1, 0, SWORD.to_string(), 1)],
        "the sword stays in the vault"
    );
    assert!(inventory_rows(&h.db_url, dead_id).await.is_empty());
}

/// A bag lifted out of the vault is carried like any held bag: dying with it
/// in hand puts the bag and what it holds on the corpse, and the vault keeps
/// nothing of it. A banked bag's contents must leave the vault's rows with
/// their bag, or a death would leave them in two places.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bag_lifted_out_of_the_vault_dies_with_its_holder() {
    let h = start_both().await;
    let (session, char_id, _) =
        provision_client(&h.auth_url, "vaultdeath", "Vaultdeath", "Human", "Warrior").await;
    seed_vault_row(&h.db_url, char_id, -1, 0, POUCH, 1).await;
    seed_vault_row(&h.db_url, char_id, 0, 0, POTION, 2).await;
    seed_vault_row(&h.db_url, char_id, -1, 1, BREAD, 7).await;
    set_char_pos(&h.db_url, char_id, 0.0, 0.0).await;
    seed_ledger_openings(&h.db_url).await;
    let token = gm_world_token(&h.auth_url, &h.db_url, "vaultdeath", &session, char_id).await;
    stand_beside(&h.db_url, char_id, "thalia").await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    enter(&mut a).await;

    a.send_bank_move_item(false, 0, None, true);
    assert_eq!(
        hand(&mut a, "lift the pouch out").await,
        Some((POUCH.to_string(), 1))
    );
    a.send_death();
    a.wait_for(
        CHANNEL_SYSTEM,
        Duration::from_secs(3),
        |m| matches!(m, ServerWorldMsg::InventorySnapshot { entries } if entries.is_empty()),
    )
    .await
    .expect("the death strip empties the hand");
    leave(a).await;

    let kept: VaultRows = vec![(-1, 1, BREAD.to_string(), 7)];
    assert_eq!(
        personal_vault_rows_when(&h.db_url, char_id, &kept).await,
        kept,
        "the vault keeps what was never lifted, and nothing of the pouch"
    );
    let pool = db::open(&h.db_url).await.expect("open pool");
    let mut on_corpse: Vec<(String, i64)> = sqlx::query_as(
        "SELECT ci.item_path, ci.count FROM corpse_items ci
         JOIN corpses c ON c.corpse_id = ci.corpse_id WHERE c.char_id = ?1",
    )
    .bind(char_id)
    .fetch_all(&pool)
    .await
    .expect("corpse items");
    on_corpse.sort();
    assert_eq!(
        on_corpse,
        vec![(POTION.to_string(), 2), (POUCH.to_string(), 1)],
        "the pouch and its potions are on the corpse"
    );
    assert!(inventory_rows(&h.db_url, char_id).await.is_empty());
    assert!(
        ledger_mismatches(&h.db_url).await.is_empty(),
        "the books balance across the lift and the death"
    );
}

/// A crash after a vault move never leaves an item in two places or in none.
/// The bag is lifted out of the vault and put in the bags (both stores dirty,
/// nothing saved), then a drop forces an immediate save, then the world dies
/// with no shutdown. The save must have written the vault with the inventory,
/// the bag's inner rows with the bag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bag_taken_out_of_the_vault_is_in_one_place_after_a_crash() {
    let mut h = start_both().await;
    let (session, char_id, token) =
        provision_client(&h.auth_url, "vaultcrash", "Vaultcrash", "Human", "Warrior").await;
    seed_vault_row(&h.db_url, char_id, -1, 0, POUCH, 1).await;
    seed_vault_row(&h.db_url, char_id, 0, 0, POTION, 2).await;
    give_char_item(&h.db_url, char_id, "base", 0, BREAD, 1).await;
    set_char_pos(&h.db_url, char_id, 0.0, 0.0).await;
    stand_beside(&h.db_url, char_id, "thalia").await;
    let mut a = WorldClient::start(token, &session, char_id).await;
    enter(&mut a).await;

    a.send_bank_move_item(false, 0, None, true);
    assert_eq!(
        hand(&mut a, "lift the pouch out").await,
        Some((POUCH.to_string(), 1))
    );
    a.send_move_item("cursor", 0, "base", 3);
    assert_eq!(hand(&mut a, "put it in the bags").await, None);
    a.send_drop_item("base", 0, 1);
    a.wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
        matches!(m, ServerWorldMsg::InventoryDelta { location, slot: 0, item_path: None, .. } if location == "base")
    })
    .await
    .expect("the loaf leaves the bags");
    // The drop's own save, awaited rather than timed; nothing else has asked
    // for one (no checkpoint is due for a minute, and nobody has left).
    let emptied = personal_vault_rows_when(&h.db_url, char_id, &Vec::new()).await;

    // The crash: the world task ends where it stands.
    h.world.take().expect("the world task").abort();
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert!(
        emptied.is_empty() && personal_vault_rows(&h.db_url, char_id).await.is_empty(),
        "the pouch and its potions left the vault's rows together"
    );
    assert_eq!(
        inventory_rows(&h.db_url, char_id).await,
        vec![
            ("bag_3".to_string(), 0, POTION.to_string(), 2),
            ("base".to_string(), 3, POUCH.to_string(), 1),
        ],
        "and are in the bags, once"
    );
}
