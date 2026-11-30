//! The migrations themselves: what must stay true of the files in `migrations/`
//! whatever the server does with the tables they make.
//!
//! - Migration 0020 (`bank_bag_contents`): both vault tables are rebuilt around
//!   `bag_slot`, so a bag can rest in a vault with what it holds (PD_W0032). The
//!   migration renames each table aside, recreates it and copies the rows
//!   across, so the thing to hold is that every row that existed before it
//!   comes through exactly, as one of the vault's own slots, and that a bag's
//!   contents then save and load beside it. The world tests cover the moves;
//!   this is the upgrade of a database that already has vault rows, which is
//!   what the host was.
//! - Every migration is embedded with LF line endings, and every migration that
//!   has shipped still has the bytes it shipped with. sqlx checksums a
//!   migration by its bytes, so a changed one refuses every database that
//!   already applied it.

// Test code may unwrap and expect: a panic is the test failing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use projectdawn_server::db::{self, BankItemRow};
use sqlx::migrate::Migrator;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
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

/// Where the migration files are, from this crate.
const MIGRATIONS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations");

/// The SHA-384 of every migration that has shipped: one line each, the version
/// and then the hash. It is the value sqlx stores when it applies the
/// migration, so `SELECT version, lower(hex(checksum)) FROM _sqlx_migrations`
/// on a migrated database prints this table.
///
/// A migration's line is added in the commit that adds the migration. Until it
/// has been applied on a host, the line may change with the file. From then on
/// neither changes again.
const SHIPPED_CHECKSUMS: &str = "
     1  bfbed8df736f0f88c2b6f97efdc751043ead23ea90fce2b699f1d1db48d8b213f9bb92669b5472c6d5a951e645bb32d0
     2  63bad404dfe6791983edcc6dfc1b9ddd5358cdd46d1d07e8e838a2bda8f36a92ba7161e4bd92659047092c37d9b64131
     3  e0877103063ae18ec55033a4f01e8e97d2882a6cec1bbc2617d6b2874d5816214f6f5995a7ec2bdfac9eedd0fcd1805e
     4  699b451447bce5c950b843b7e71b2347387b3936635c1af495d609af6568579ca6594c9fb8126ab462b58a86c0169053
     5  2b039f217c9caed35028f2ee24bee15ceec1abfd95c3aa6f8727159ed3a1b452016da64553ab2570274511696ae1a04f
     6  d2f1204e605dd3ba2ac2f42628f111a3d1c1430483f0375519e9edfee7a8d207d140f4397f3eec5429f6da8802e30da4
     7  0ddfaa4ae43956c1a191fc154a97b16f1efcf0750e18bc1925d0235518a6dc438abef89f910684b70bdbaa59f51ed780
     8  630f903375b80e8394fd5081cac1ac9c1008721431e51824b571246264799e1012148cbf45780781f8b0763b80057527
     9  6be4407d6dd40329d13806d16017cf234d1fefe38fa3aefae6bde5160081506dea6b9413501c287911543cc71ce99e9c
    10  af63ad0591ad4f4449c52e2930b2081af005a064a67650f0af4372d9929cfbcde3df4226a3a8a81ddd0fec6f33724353
    11  2151ef26fe41b742a8f63d5d761d03c1a62a873683ec44e10da3ff58565d6f76e60ad018bf0ad8ca806a9816b7edb037
    13  499080f2a122f4b94e3b723b3c70342f8cf030d7447067cc47b4b34f816648e77df0507b32e59d428582077f959acbad
    14  3634a520720f16fdf885f6ba9edda8ca3f90f0f9d9a90f07bd31b95ef38bd117c13d4b98439336167f7f17f4eb746e81
    15  e9a49d44205e32e3c1302cd873f5e47ce9dea76f896900bece22bd1e7ae40634f6edafc04f1ae7b059cf6ac7a57aaed7
    16  913606de3c035d130afdeea6c1dd170b8ca22431d9c5fa3414b3d0b23779bb474043e9f1a94fc05fc8101a2728adc4fb
    17  525d5e204ddb2a912b3203455a24e3e3f6ef9dbc91980df2bcc84abb3e6c662f7120e5482132fc99d5d284e3da0e1cff
    18  7eef15e1eb1d8ab162141922d1efbccc54acff2c9288f28c8acf3f0167d83864f85deaaa1b5cafc8ed1e02d13bb8bf23
    19  060dbe542643ceb416265cec9029ab9b20c794e93766333ef270d633bd76581425547fec8955de7e7b9612440d18e38b
    20  18ff8fc3df1563be4f6a2752b27a66a0b82433ab91350ebec0097ed45e36547a285c73b3fc3730bdce0117e64cc242b6
";

/// `SHIPPED_CHECKSUMS` as version to hash.
fn shipped_checksums() -> BTreeMap<i64, &'static str> {
    let lines: Vec<&str> = SHIPPED_CHECKSUMS
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let pins: BTreeMap<i64, &str> = lines
        .iter()
        .map(|line| {
            let mut parts = line.split_whitespace();
            let version = parts
                .next()
                .and_then(|v| v.parse().ok())
                .expect("a line starts with the migration's version");
            let hash = parts.next().expect("then the migration's hash");
            (version, hash)
        })
        .collect();
    assert_eq!(pins.len(), lines.len(), "a version is listed twice");
    pins
}

/// Everything about one copy of the migrations that disagrees with the pins:
/// a migration whose bytes changed, one with no line, and a line whose
/// migration is gone (a database that applied it refuses a build without it).
fn pin_problems(copy: &str, migrations: &Migrator, pins: &BTreeMap<i64, &str>) -> Vec<String> {
    let mut problems = Vec::new();
    for m in migrations.iter() {
        let name = format!("{:04} ({})", m.version, m.description);
        let hash = hex::encode(&m.checksum);
        match pins.get(&m.version) {
            None => problems.push(format!(
                "{copy}: {name} has no line in SHIPPED_CHECKSUMS. If this change adds it, \
                 the line is `{:>6}  {hash}`",
                m.version
            )),
            Some(pinned) if *pinned != hash => problems.push(format!(
                "{copy}: {name} no longer has the bytes it shipped with"
            )),
            Some(_) => {}
        }
    }
    for version in pins.keys() {
        if !migrations.version_exists(*version) {
            problems.push(format!(
                "{copy}: migration {version:04} has shipped and is missing"
            ));
        }
    }
    problems
}

/// An applied migration never changes again, not even in a comment: a server
/// refuses to boot on a database that applied different bytes ("migration N
/// was previously applied but has been modified"). A merge once reworded a
/// comment in a migration the host had applied weeks before, and every test
/// still passed, because each one migrates a fresh database; the build would
/// have refused the host's database on the day it was deployed. This holds
/// every shipped migration to its hash on whatever branch the suite runs.
///
/// Two copies are held to the pins: the files as they are on disk now, and the
/// copy `migrate!` embedded in this build, which is what a server built from
/// this tree would run.
#[tokio::test]
async fn every_shipped_migration_keeps_its_bytes() {
    let pins = shipped_checksums();
    let on_disk = Migrator::new(Path::new(MIGRATIONS_DIR))
        .await
        .expect("read migrations/");
    let embedded = sqlx::migrate!("../../migrations");

    let mut problems = pin_problems("migrations/ on disk", &on_disk, &pins);
    problems.extend(pin_problems("embedded in this build", &embedded, &pins));
    assert!(
        problems.is_empty(),
        "{}\n\nA migration that a host has applied must keep its bytes, comments included. \
         Put the file back as it shipped (`git checkout <the deploy branch> -- \
         migrations/<file>`) and make the change in a new migration.",
        problems.join("\n")
    );
}
