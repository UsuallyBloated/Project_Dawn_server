//! Migration 0020 (`bank_bag_contents`): both vault tables are rebuilt around
//! `bag_slot`, so a bag can rest in a vault with what it holds (PD_W0032). The
//! migration renames each table aside, recreates it and copies the rows across,
//! so the thing to hold is that every row that existed before it comes through
//! exactly, as one of the vault's own slots, and that a bag's contents then
//! save and load beside it. The world tests cover the moves; this file is the
//! upgrade of a database that already has vault rows, which is what the host
//! will be.

// Test code may unwrap and expect: a panic is the test failing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use projectdawn_server::db::{self, BankItemRow};
use std::borrow::Cow;
use tempfile::TempDir;

const BREAD: &str = "res://data/loot/items/bread_loaf.tres";
const SWORD: &str = "res://data/loot/items/iron_short_sword.tres";
const POUCH: &str = "res://data/loot/items/small_pouch.tres";
const POTION: &str = "res://data/loot/items/minor_healing_potion.tres";

/// The vault migration's version: the file is `0020_bank_bag_contents.sql`.
const VAULT_MIGRATION: i64 = 20;

fn vault_row(bag_slot: i32, slot: i32, path: &str, count: i32) -> BankItemRow {
    BankItemRow {
        bag_slot,
        slot,
        item_path: path.into(),
        count,
    }
}

fn as_tuples(rows: &[BankItemRow]) -> Vec<(i32, i32, String, i32)> {
    rows.iter()
        .map(|r| (r.bag_slot, r.slot, r.item_path.clone(), r.count))
        .collect()
}

#[tokio::test]
async fn migration_0020_keeps_every_vault_row_and_then_holds_a_bags_contents() {
    let tmp = TempDir::new().expect("tempdir");
    let url = format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("vault_migration.db").display()
    );
    let pool = db::open(&url).await.expect("open pool");

    // The database as the host has it today: every migration before the
    // vault's, with an account, two characters and rows in both vaults.
    let mut before = sqlx::migrate!("../../migrations");
    let earlier: Vec<_> = before
        .migrations
        .iter()
        .filter(|m| m.version < VAULT_MIGRATION)
        .cloned()
        .collect();
    assert!(
        before
            .migrations
            .iter()
            .any(|m| m.version == VAULT_MIGRATION),
        "the vault migration is version {VAULT_MIGRATION}"
    );
    before.migrations = Cow::Owned(earlier);
    before.run(&pool).await.expect("migrate up to the vault's");

    let account_id = db::create_account(&pool, "vaultmig", "hunter2!", None)
        .await
        .expect("create account");
    let first = db::create_character(&pool, account_id, "Vaultmig", "Human", "Warrior")
        .await
        .expect("create character");
    let second = db::create_character(&pool, account_id, "Vaultmigtwo", "Human", "Cleric")
        .await
        .expect("create character");
    for (char_id, slot, path, count) in [
        (first, 0, BREAD, 17),
        (first, 9, SWORD, 1),
        (second, 3, BREAD, 2),
    ] {
        sqlx::query(
            "INSERT INTO bank_items (char_id, slot, item_path, count) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(char_id)
        .bind(slot)
        .bind(path)
        .bind(count)
        .execute(&pool)
        .await
        .expect("seed the personal vault");
    }
    sqlx::query(
        "INSERT INTO account_bank_items (account_id, slot, item_path, count)
         VALUES (?1, 1, ?2, 4)",
    )
    .bind(account_id)
    .bind(POTION)
    .execute(&pool)
    .await
    .expect("seed the shared vault");

    // The upgrade.
    db::migrate(&pool).await.expect("the vault migration");

    assert_eq!(
        as_tuples(&db::load_bank_items(&pool, first).await.expect("load")),
        vec![
            (-1, 0, BREAD.to_string(), 17),
            (-1, 9, SWORD.to_string(), 1)
        ],
        "every row comes through as one of the vault's own slots"
    );
    assert_eq!(
        as_tuples(&db::load_bank_items(&pool, second).await.expect("load")),
        vec![(-1, 3, BREAD.to_string(), 2)]
    );
    assert_eq!(
        as_tuples(
            &db::load_account_bank_items(&pool, account_id)
                .await
                .expect("load")
        ),
        vec![(-1, 1, POTION.to_string(), 4)]
    );
    let leftovers: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE '%pre_0020%'")
            .fetch_one(&pool)
            .await
            .expect("sqlite_master");
    assert_eq!(leftovers, 0, "the tables renamed aside are gone");

    // A bag and what it holds now save and load together, in both vaults,
    // with two bags' inner slot 0 side by side (the reason for the new key).
    let personal = [
        vault_row(-1, 0, BREAD, 17),
        vault_row(-1, 4, POUCH, 1),
        vault_row(-1, 5, POUCH, 1),
        vault_row(4, 0, POTION, 2),
        vault_row(5, 0, BREAD, 6),
    ];
    let shared = [vault_row(-1, 0, POUCH, 1), vault_row(0, 3, BREAD, 1)];
    db::save_stores_atomic(
        &pool,
        first,
        account_id,
        None,
        None,
        None,
        Some(&personal),
        Some(&shared),
        &[],
    )
    .await
    .expect("save both vaults");
    assert_eq!(
        as_tuples(&db::load_bank_items(&pool, first).await.expect("load")),
        as_tuples(&personal)
    );
    assert_eq!(
        as_tuples(
            &db::load_account_bank_items(&pool, account_id)
                .await
                .expect("load")
        ),
        as_tuples(&shared)
    );
    // The other character's vault was not the one saved.
    assert_eq!(
        db::load_bank_items(&pool, second)
            .await
            .expect("load")
            .len(),
        1
    );
    // A character deleted outright takes its vault rows with it, the bag's
    // contents among them (the foreign key survived the rebuild).
    sqlx::query("DELETE FROM characters WHERE id = ?1")
        .bind(first)
        .execute(&pool)
        .await
        .expect("delete the character");
    assert!(db::load_bank_items(&pool, first)
        .await
        .expect("load")
        .is_empty());
}

/// sqlx checksums a migration by its bytes and refuses to boot on a database
/// whose applied migrations do not match ("migration N was previously applied
/// but has been modified"). The host builds on Linux, so its checksums are of
/// LF files; a Windows checkout with `core.autocrlf` on used to check some of
/// these out with CRLF, and a server built there refused every database an LF
/// build had migrated. `.gitattributes` pins them to LF; this fails in a
/// checkout that still holds a CRLF copy from before the pin.
#[test]
fn every_migration_is_embedded_with_lf_line_endings() {
    let crlf: Vec<String> = sqlx::migrate!("../../migrations")
        .iter()
        .filter(|m| m.sql.contains('\r'))
        .map(|m| format!("{:04} {}", m.version, m.description))
        .collect();
    assert!(
        crlf.is_empty(),
        "CRLF in {crlf:?}: delete those files from migrations/ and run \
         `git checkout -- migrations/` (the .gitattributes rule writes them back as LF)"
    );
}
