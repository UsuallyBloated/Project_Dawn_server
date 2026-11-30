//! Random client input through the server's real code, to find what a client
//! could break before a player does. Two parts: random messages through the
//! message handler (a panic there is the finding), and random sittings at the
//! banker through the item-vault step, held to the rule that no item is made
//! or lost (further down). Two users: the `cargo fuzz` targets (the `fuzz/`
//! crate at the repository root, `fuzzing` feature) and the soak tests below,
//! which run in every `cargo test`. Compiled for those only, so none of this
//! reaches the server that is deployed. A panic in the handler would drop the
//! player who sent it (the narrow containment, `tick::intake`), and before
//! that the whole server went down; a panic in a tick step still ends the
//! world loop.

use super::inventory::{self, ItemVault, PlayerInventory, VaultKind};
use super::tick::{run_item_bank_ops, BankOp};
use super::{connection::PerConnection, handlers, items};
use crate::db::{BankItemRow, InventoryRow};
use protocol::world::Coins;
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

const CLIENT: renet::ClientId = 1;

/// Decode `data` as one client message, as the wire would, and handle it.
pub fn decode_and_handle(data: &[u8]) {
    if let Some(msg) = handlers::decode_client(data, CLIENT) {
        handle(msg);
    }
}

/// Build a well-formed client message from `data` (any variant, any field
/// values: odd strings, non-finite floats, extreme numbers) and handle it.
/// Reaches the handlers' own code far more often than raw bytes, which mostly
/// fail to decode.
pub fn handle_arbitrary(data: &[u8]) {
    let mut input = arbitrary::Unstructured::new(data);
    if let Ok(msg) =
        <protocol::world::ClientWorldMsg as arbitrary::Arbitrary>::arbitrary(&mut input)
    {
        handle(msg);
    }
}

/// Handle one message for a fresh character in the world, the way the tick's
/// intake does. The character is a GM, so the dev commands' arms are reached
/// too.
fn handle(msg: protocol::world::ClientWorldMsg) {
    let mut server = renet::RenetServer::new(super::connection_config());
    server.add_connection(CLIENT);
    let mut conn = PerConnection::from_spawn(spawn(), Instant::now());
    conn.in_world = true;
    conn.is_gm = true;
    let _ = handlers::handle_message(&mut server, &mut conn, CLIENT, msg, Instant::now());
}

// ---------------------------------------------------------------------------
// The bank sitting: the item-vault step under random clicks.
//
// The message handler only queues a bank intent; the step that applies it
// (tick/banking.rs) is where a stack moves between the bags, the hand and the
// two vaults, so it is where a dupe would be. A sitting builds a character
// beside the banker from the input's bytes, then plays moves, destroys and
// ticks of bank intents (any slot numbers, any location strings), and after
// each one holds the stores to `assert_sound` and a bank tick to the rules in
// `bank_tick`. A failed assertion is the finding: a dupe, a loss, a store the
// next save would miss, or a ledger row that is not what happened.
// ---------------------------------------------------------------------------

const BREAD: &str = "res://data/loot/items/bread_loaf.tres";
const WATER: &str = "res://data/loot/items/water_flask.tres";
const SWORD: &str = "res://data/loot/items/iron_short_sword.tres";
const POTION: &str = "res://data/loot/items/minor_healing_potion.tres";
const POUCH: &str = "res://data/loot/items/small_pouch.tres";
/// The starting kit's shirt: NO DROP, so the shared vault must refuse it,
/// loose or inside a bag.
const NO_DROP_SHIRT: &str = "res://data/loot/items/ragged_shirt.tres";

/// The most steps one sitting plays, so a long input stays quick.
const MAX_SITTING_STEPS: usize = 64;

type Totals = BTreeMap<String, u64>;

fn add_stacks(into: &mut Totals, stacks: Vec<(String, u32)>) {
    for (path, count) in stacks {
        *into.entry(path).or_insert(0) += u64::from(count);
    }
}

fn totals_of(stacks: Vec<(String, u32)>) -> Totals {
    let mut out = Totals::new();
    add_stacks(&mut out, stacks);
    out
}

/// Every item the character owns, wherever it is: bags, worn, hand, both vaults.
fn holdings(conn: &PerConnection) -> Totals {
    let mut out = totals_of(conn.inventory.all_stacks());
    add_stacks(&mut out, conn.bank_items.all_stacks());
    add_stacks(&mut out, conn.account_bank_items.all_stacks());
    out
}

fn is_bag(path: &str) -> bool {
    items::bag_num_slots(path).is_some()
}

/// The inventory less an EMPTY contents store under a hand that holds no bag:
/// nothing is saved of one, so it is not a difference.
fn without_stale_store(inv: &PlayerInventory) -> PlayerInventory {
    let mut out = inv.clone();
    let holds_bag = out.cursor.as_ref().is_some_and(|e| is_bag(&e.item_path));
    if !holds_bag && !out.bag_key_is_nonempty(inventory::CURSOR_BAG_KEY) {
        out.bags.remove(&inventory::CURSOR_BAG_KEY);
    }
    out
}

/// A vault holds only what its rules allow, and is exactly what a save and a
/// load of it give back (otherwise a restart would change what a player owns).
fn assert_vault_sound(v: &ItemVault, when: &str) {
    for (i, slot) in v.slots.iter().enumerate() {
        let bag_slots = slot
            .as_ref()
            .and_then(|e| items::bag_num_slots(&e.item_path))
            .map(|n| n as usize);
        let contents = u8::try_from(i).ok().and_then(|k| v.bags.get(&k));
        assert_eq!(
            bag_slots,
            contents.map(Vec::len),
            "a contents store exactly where a bag rests: vault slot {i}, {when}"
        );
        for inner in contents.into_iter().flatten().flatten() {
            assert!(
                !is_bag(&inner.item_path),
                "a bag inside the bag in vault slot {i}, {when}"
            );
        }
    }
    assert!(
        v.bags.keys().all(|k| usize::from(*k) < v.slots.len()),
        "a contents store past the vault's slots, {when}"
    );
    // The rule itself, not `ItemVault::refuses`: the check must not lean on
    // the code it is checking.
    for (path, _) in v.all_stacks() {
        assert!(
            !(v.kind == VaultKind::Shared && items::is_no_drop(&path)),
            "NO DROP {path} in the shared vault, {when}"
        );
    }
    assert_eq!(
        &ItemVault::from_rows(v.kind, &v.to_rows()),
        v,
        "the vault is not what a save and a load give back, {when}"
    );
}

/// The inventory's own rules: contents exist only under a bag (a base slot
/// holding one, or the hand), and a save and a load keep every item.
fn assert_inventory_sound(inv: &PlayerInventory, when: &str) {
    for (key, arr) in &inv.bags {
        if arr.iter().all(Option::is_none) {
            continue;
        }
        let holder = if *key == inventory::CURSOR_BAG_KEY {
            inv.cursor.as_ref()
        } else {
            inv.base.get(usize::from(*key)).and_then(|s| s.as_ref())
        };
        assert!(
            holder.is_some_and(|e| is_bag(&e.item_path)),
            "contents under key {key} with no bag holding them, {when}"
        );
    }
    assert_eq!(
        totals_of(PlayerInventory::from_rows(&inv.to_rows()).all_stacks()),
        totals_of(inv.all_stacks()),
        "the inventory is not what a save and a load give back, {when}"
    );
}

/// What a sitting counted, for the soak's own check that it reached the vault.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct SittingReport {
    /// Ticks of bank intents played.
    pub bank_ticks: usize,
    /// Ledger rows the step queued: stacks that crossed into or out of a vault.
    pub crossings: usize,
}

fn draw_stack(
    u: &mut arbitrary::Unstructured,
    bags: bool,
    no_drop: bool,
) -> arbitrary::Result<Option<(&'static str, i32)>> {
    let path = match u.int_in_range(0..=9u8)? {
        0..=2 => return Ok(None),
        3 | 4 => BREAD,
        5 => WATER,
        6 => SWORD,
        7 => POTION,
        8 if bags => POUCH,
        9 if no_drop => NO_DROP_SHIRT,
        _ => BREAD,
    };
    // A stack as the game makes them: one to the item's stack size.
    let cap = items::max_stack(path).clamp(1, 40);
    let count = if cap == 1 {
        1
    } else {
        u.int_in_range(1..=cap)?
    };
    Ok(Some((path, count as i32)))
}

/// A slot number: usually a small one (one past the end included), sometimes
/// anything a client could put on the wire.
fn draw_slot(u: &mut arbitrary::Unstructured, small_max: u32) -> arbitrary::Result<u32> {
    if u.ratio(1u8, 8u8)? {
        u.arbitrary()
    } else {
        u.int_in_range(0..=small_max)
    }
}

fn draw_location(u: &mut arbitrary::Unstructured) -> arbitrary::Result<(String, u32)> {
    let base_max = inventory::BASE_SLOT_COUNT as u32;
    Ok(match u.int_in_range(0..=11u8)? {
        0..=3 => ("base".to_string(), draw_slot(u, base_max)?),
        4..=7 => (
            format!("bag_{}", u.int_in_range(0..=base_max)?),
            draw_slot(u, 5)?,
        ),
        8 | 9 => ("cursor".to_string(), 0),
        // The held bag's own slots, which every mutating entry refuses.
        10 => (
            format!("bag_{}", inventory::CURSOR_BAG_KEY),
            draw_slot(u, 5)?,
        ),
        _ => {
            let odd = [
                "",
                "equip",
                "vault",
                "bank",
                "bag_",
                "bag_-1",
                "bag_256",
                "bag_4294967296",
                "BASE",
                "cursor ",
            ];
            (u.choose(&odd)?.to_string(), u.arbitrary()?)
        }
    })
}

fn draw_vault_cell(u: &mut arbitrary::Unstructured) -> arbitrary::Result<(u32, Option<u32>)> {
    let vault_slot = draw_slot(u, inventory::BANK_VAULT_SLOTS as u32)?;
    let inner_slot = if u.ratio(2u8, 5u8)? {
        Some(draw_slot(u, 5)?)
    } else {
        None
    };
    Ok((vault_slot, inner_slot))
}

fn draw_bank_op(u: &mut arbitrary::Unstructured) -> arbitrary::Result<BankOp> {
    let shared = u.ratio(1u8, 3u8)?;
    Ok(match u.int_in_range(0..=5u8)? {
        0 | 1 => {
            let (src_location, src_slot) = draw_location(u)?;
            BankOp::Store {
                shared,
                src_location,
                src_slot,
            }
        }
        2 => {
            let (vault_slot, inner_slot) = draw_vault_cell(u)?;
            BankOp::Withdraw {
                shared,
                vault_slot,
                inner_slot,
            }
        }
        _ => {
            let (vault_slot, inner_slot) = draw_vault_cell(u)?;
            BankOp::Move {
                shared,
                vault_slot,
                inner_slot,
                to_cursor: u.arbitrary()?,
            }
        }
    })
}

/// The character's stores as the game could have left them: stacks in the
/// bags, pouches with things in them, maybe something in the hand, and the
/// same in both vaults (nothing NO DROP in the shared one).
fn draw_stores(
    u: &mut arbitrary::Unstructured,
) -> arbitrary::Result<(PlayerInventory, ItemVault, ItemVault)> {
    let mut rows: Vec<InventoryRow> = Vec::new();
    let mut push = |location: String, slot: usize, stack: (&str, i32)| {
        rows.push(InventoryRow {
            location,
            slot: slot as i32,
            item_path: stack.0.to_string(),
            count: stack.1,
        });
    };
    for slot in 0..inventory::BASE_SLOT_COUNT {
        let Some(stack) = draw_stack(u, true, true)? else {
            continue;
        };
        push("base".to_string(), slot, stack);
        if stack.0 == POUCH {
            for inner in 0..4 {
                if let Some(inside) = draw_stack(u, false, true)? {
                    push(format!("bag_{slot}"), inner, inside);
                }
            }
        }
    }
    if let Some(stack) = draw_stack(u, true, true)? {
        push("cursor".to_string(), 0, stack);
        if stack.0 == POUCH {
            for inner in 0..4 {
                if let Some(inside) = draw_stack(u, false, true)? {
                    push(format!("bag_{}", inventory::CURSOR_BAG_KEY), inner, inside);
                }
            }
        }
    }
    let mut vault = |kind: VaultKind| -> arbitrary::Result<ItemVault> {
        let no_drop = kind == VaultKind::Personal;
        let mut rows: Vec<BankItemRow> = Vec::new();
        for slot in 0..kind.slots() {
            let Some((path, count)) = draw_stack(u, true, no_drop)? else {
                continue;
            };
            rows.push(BankItemRow {
                bag_slot: -1,
                slot: slot as i32,
                item_path: path.to_string(),
                count,
            });
            if path == POUCH {
                for inner in 0..4 {
                    if let Some((inside, n)) = draw_stack(u, false, no_drop)? {
                        rows.push(BankItemRow {
                            bag_slot: slot as i32,
                            slot: inner,
                            item_path: inside.to_string(),
                            count: n,
                        });
                    }
                }
            }
        }
        Ok(ItemVault::from_rows(kind, &rows))
    };
    let personal = vault(VaultKind::Personal)?;
    let shared = vault(VaultKind::Shared)?;
    Ok((PlayerInventory::from_rows(&rows), personal, shared))
}

/// Everything a sitting holds the stores to after a step.
fn assert_sound(conn: &PerConnection, expected: &Totals, when: &str) {
    assert_eq!(
        &holdings(conn),
        expected,
        "an item was made or lost, {when}"
    );
    assert_vault_sound(&conn.bank_items, when);
    assert_vault_sound(&conn.account_bank_items, when);
    assert_inventory_sound(&conn.inventory, when);
}

/// One tick of bank intents through the real step, held to its rules:
/// * nothing is made or lost (`assert_sound`, by the caller's totals);
/// * a store that changed is marked dirty, or the next save would write one
///   side of a move and not the other, which is a dupe at the next login;
/// * the ledger rows queued say exactly what crossed into and out of each
///   vault, and none of them moves the account's holdings.
fn bank_tick(
    server: &mut renet::RenetServer,
    connections: &mut HashMap<renet::ClientId, PerConnection>,
    ops: Vec<BankOp>,
    expected: &Totals,
) -> usize {
    let when = format!("after the bank tick {ops:?}");
    let (inv_before, personal_before, shared_before, rows_before) = {
        let Some(conn) = connections.get_mut(&CLIENT) else {
            return 0;
        };
        conn.inventory_dirty = false;
        conn.bank_items_dirty = false;
        conn.account_bank_items_dirty = false;
        (
            conn.inventory.clone(),
            conn.bank_items.clone(),
            conn.account_bank_items.clone(),
            conn.item_events.len(),
        )
    };
    run_item_bank_ops(server, connections, CLIENT, ops);
    assert!(
        connections.contains_key(&CLIENT),
        "the bank step dropped the connection, {when}"
    );
    let Some(conn) = connections.get(&CLIENT) else {
        return 0;
    };
    assert_sound(conn, expected, &when);
    assert!(
        conn.bank_items == personal_before || conn.bank_items_dirty,
        "the vault changed and was not marked for saving, {when}"
    );
    assert!(
        conn.account_bank_items == shared_before || conn.account_bank_items_dirty,
        "the shared vault changed and was not marked for saving, {when}"
    );
    assert!(
        without_stale_store(&conn.inventory) == without_stale_store(&inv_before)
            || conn.inventory_dirty,
        "the inventory changed and was not marked for saving, {when}"
    );
    // The ledger against what the vaults did: per vault and item, rows in
    // less rows out is the change in what the vault holds.
    let queued = &conn.item_events[rows_before..];
    for (vault, before, detail) in [
        (&conn.bank_items, &personal_before, VaultKind::Personal),
        (&conn.account_bank_items, &shared_before, VaultKind::Shared),
    ] {
        let mut flow: BTreeMap<String, i64> = BTreeMap::new();
        for row in queued {
            if row.detail.as_deref() != Some(detail.ledger_detail()) {
                continue;
            }
            let path = row.item_path.clone().unwrap_or_default();
            assert!(
                matches!(row.action, "bank_in" | "bank_out"),
                "a {} row from the bank step, {when}",
                row.action
            );
            let sign = if row.action == "bank_in" { 1 } else { -1 };
            *flow.entry(path).or_insert(0) += sign * row.count;
        }
        let mut change: BTreeMap<String, i64> = BTreeMap::new();
        for (path, n) in totals_of(vault.all_stacks()) {
            *change.entry(path).or_insert(0) += n as i64;
        }
        for (path, n) in totals_of(before.all_stacks()) {
            *change.entry(path).or_insert(0) -= n as i64;
        }
        flow.retain(|_, n| *n != 0);
        change.retain(|_, n| *n != 0);
        assert_eq!(
            flow,
            change,
            "the ledger's {} rows are not what the vault did, {when}",
            detail.ledger_detail()
        );
    }
    for row in queued {
        assert!(
            row.count > 0 && row.delta == 0 && row.copper == 0,
            "a bank row that moves the holdings or counts nothing: {row:?}, {when}"
        );
    }
    queued.len()
}

fn sitting(u: &mut arbitrary::Unstructured, report: &mut SittingReport) -> arbitrary::Result<()> {
    let (inv, personal, shared) = draw_stores(u)?;
    let mut server = renet::RenetServer::new(super::connection_config());
    server.add_connection(CLIENT);
    let mut conn = PerConnection::from_spawn(spawn(), Instant::now());
    conn.in_world = true;
    conn.inventory = inv;
    conn.bank_items = personal;
    conn.account_bank_items = shared;
    let mut expected = holdings(&conn);
    assert_sound(&conn, &expected, "as the sitting began");
    let mut connections: HashMap<renet::ClientId, PerConnection> = HashMap::new();
    connections.insert(CLIENT, conn);

    for _ in 0..MAX_SITTING_STEPS {
        if u.is_empty() {
            break;
        }
        match u.int_in_range(0..=9u8)? {
            // A move between the bags and the hand, valid or not.
            0 | 1 => {
                let (src, dst) = (draw_location(u)?, draw_location(u)?);
                if let Some(conn) = connections.get_mut(&CLIENT) {
                    let _ = conn.inventory.move_across(&src.0, src.1, &dst.0, dst.1);
                    assert_sound(conn, &expected, &format!("after moving {src:?} to {dst:?}"));
                }
            }
            // A destroy: the one step here that may take items out of the world.
            2 => {
                let (loc, slot) = draw_location(u)?;
                let count = draw_slot(u, 20)?;
                if let Some(conn) = connections.get_mut(&CLIENT) {
                    if let Ok((path, removed)) = conn.inventory.destroy_at(&loc, slot, count) {
                        let left = expected.entry(path.clone()).or_insert(0);
                        assert!(
                            *left >= u64::from(removed),
                            "destroyed more {path} than existed"
                        );
                        *left -= u64::from(removed);
                        expected.retain(|_, n| *n != 0);
                    }
                    assert_sound(
                        conn,
                        &expected,
                        &format!("after destroying {count} at {loc:?} {slot}"),
                    );
                }
            }
            // A tick of bank intents, one to four of them.
            _ => {
                let n = u.int_in_range(1..=4usize)?;
                let ops = (0..n)
                    .map(|_| draw_bank_op(u))
                    .collect::<arbitrary::Result<Vec<_>>>()?;
                report.crossings += bank_tick(&mut server, &mut connections, ops, &expected);
                report.bank_ticks += 1;
            }
        }
    }
    Ok(())
}

/// A bank sitting built from `data` and played to its end (the fuzz entry).
/// An input the builder cannot finish a step from just ends there.
pub fn bank_sitting(data: &[u8]) -> SittingReport {
    let mut input = arbitrary::Unstructured::new(data);
    let mut report = SittingReport::default();
    let _ = sitting(&mut input, &mut report);
    report
}

/// A level 20 Human Cleric at the starter spawn with some coin, standing in
/// for a loaded character.
pub(crate) fn spawn() -> crate::db::CharacterSpawn {
    crate::db::CharacterSpawn {
        char_id: CLIENT as i64,
        account_id: CLIENT as i64,
        name: "Fuzzer".into(),
        race: "Human".into(),
        class: "Cleric".into(),
        level: 20,
        xp: 0,
        xp_to_next: 100,
        strength: 10,
        dexterity: 10,
        agility: 10,
        intelligence: 10,
        wisdom: 10,
        charisma: 10,
        constitution: 10,
        max_hp: 100.0,
        max_mp: 100.0,
        max_stamina: 100.0,
        hp: 100.0,
        mp: 100.0,
        stamina: 100.0,
        coins: Coins {
            platinum: 1,
            gold: 1,
            silver: 1,
            copper: 1,
        },
        bank_coins: Coins {
            platinum: 1,
            gold: 1,
            silver: 1,
            copper: 1,
        },
        zone: None,
        pos: (0.0, 0.0, 0.0),
        yaw: 0.0,
        bind: None,
        hunger: 14400.0,
        thirst: 14400.0,
        alignment: None,
        factions: Vec::new(),
        completed_quests: Vec::new(),
        active_quests: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use rand::{RngCore, SeedableRng};

    /// Whole UTF-8 characters, one to four bytes each, for the byte streams
    /// below: `arbitrary` keeps only the valid UTF-8 at the start of a
    /// string's bytes, which for uniformly random bytes is about two ASCII
    /// characters, too short and too plain to reach a multibyte cut.
    const CHARS: [&str; 8] = ["a", "Z", " ", "/", "é", "ß", "€", "😀"];

    /// The soak: twenty thousand random, well-formed client messages through
    /// the handler, from a fixed seed so a failure reproduces. Half are built
    /// from random bytes, half from a stream of whole UTF-8 characters, so
    /// strings come out long and multibyte (the October chat crash was a byte
    /// slice through a two-byte letter). Any panic fails the test. A
    /// coverage-guided run of the same thing is
    /// `cargo +nightly fuzz run handle_arbitrary` (fuzz/README.md).
    #[test]
    fn random_client_messages_never_panic_the_handler() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x5044_5f57);
        let mut buf: Vec<u8> = Vec::with_capacity(2048);
        for i in 0..20_000 {
            buf.clear();
            let len = (rng.next_u32() as usize) % 1024;
            if i % 2 == 0 {
                buf.resize(len, 0);
                rng.fill_bytes(&mut buf);
            } else {
                // Four random bytes first: they pick the message type, which
                // a stream of eight characters could only reach a few of.
                buf.extend_from_slice(&rng.next_u32().to_le_bytes());
                while buf.len() < len {
                    let c = CHARS[(rng.next_u32() as usize) % CHARS.len()];
                    buf.extend_from_slice(c.as_bytes());
                }
            }
            super::handle_arbitrary(&buf);
        }
    }

    /// The bank soak: four thousand random sittings at the banker through the
    /// real item-vault step (stores, withdrawals and clicks on vault cells,
    /// with any slot numbers a client could send), from a fixed seed. Every
    /// tick is held to the rules in `bank_tick`: nothing made or lost, every
    /// changed store marked for saving, the ledger rows exactly what crossed.
    /// The coverage-guided run is `cargo +nightly fuzz run bank_sitting`.
    #[test]
    fn random_bank_sittings_never_make_or_lose_an_item() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x5044_5f57_3332);
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        let (mut ticks, mut crossings) = (0usize, 0usize);
        for _ in 0..4_000 {
            buf.clear();
            buf.resize(64 + (rng.next_u32() as usize) % 700, 0);
            rng.fill_bytes(&mut buf);
            let report = super::bank_sitting(&buf);
            ticks += report.bank_ticks;
            crossings += report.crossings;
        }
        // The soak means nothing if the banker refused everyone or nothing
        // ever fitted: it has to have moved stacks, many times.
        assert!(ticks > 20_000, "only {ticks} bank ticks were played");
        assert!(
            crossings > 5_000,
            "only {crossings} stacks crossed into or out of a vault"
        );
    }

    /// The raw-bytes entry runs on an honest message and on garbage without
    /// panicking, so a fuzz run's first crash is a real one and not the harness.
    #[test]
    fn the_entry_handles_a_message_and_garbage() {
        let say = protocol::world::ClientWorldMsg::Chat {
            channel: protocol::world::ChatChannel::Say,
            text: "hello".into(),
            target_name: None,
        };
        let bytes =
            bincode::serde::encode_to_vec(&say, bincode::config::standard()).expect("encode");
        super::decode_and_handle(&bytes);
        super::decode_and_handle(&[0xff; 64]);
        super::decode_and_handle(&[]);
    }
}
