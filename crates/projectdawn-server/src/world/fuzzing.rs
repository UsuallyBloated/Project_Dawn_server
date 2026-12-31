//! Random client input through the server's real code, to find what a client
//! could break before a player does. Three parts: random messages through the
//! message handler (a panic there is the finding), random sittings at the
//! banker through the item-vault step, held to the rule that no item is made
//! or lost, and random walks through the movement step, held to the rules of
//! where a body may be (both further down). Two users: the `cargo fuzz` targets (the `fuzz/`
//! crate at the repository root, `fuzzing` feature) and the soak tests below,
//! which run in every `cargo test`. Compiled for those only, so none of this
//! reaches the server that is deployed. A panic in the handler would drop the
//! player who sent it (the narrow containment, `tick::intake`), and before
//! that the whole server went down; a panic in a tick step still ends the
//! world loop.

use super::connection::{PerConnection, Vec3f};
use super::doors::{doorway_held, Passer};
use super::inventory::{self, ItemVault, PlayerInventory, VaultKind};
use super::obstacles::{
    Obstacles, Prism, Span, BODY_HEIGHT, BODY_RADIUS, FLAG_DOOR, FLAG_SIGHT, FLAG_STAND, FLAG_WALK,
    FREE_SLACK, P2, PIECE_STRETCH, SUBSTEP,
};
use super::terrain::{Terrain, SLOPE_LIMIT_DEG, SLOPE_SLACK};
use super::tick::{apply_fling, apply_fly, breathe, run_body_step, run_item_bank_ops, BankOp};
use super::water::{River, RiverPoint, Water, Waters};
use super::{fall, handlers, items};
use super::{FLY_BOOST, FLY_CEILING, RUN_SPEED, STALE_MOVE_THRESHOLD, TICK_DT};
use crate::db::{BankItemRow, InventoryRow};
use protocol::world::{ClientWorldMsg, Coins, Vec3};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

mod keep_away;
pub use keep_away::{mob_keep_away, KeepAwayReport};
mod mobs;
pub use mobs::{mob_chase, ChaseReport};
mod ring;
pub use ring::{mob_ring, RingReport};
mod round;
pub use round::{mob_way_round, RoundReport};
mod vehicles;
pub use vehicles::{vehicle_voyage, VoyageReport};
// Its sockets and sessions are its own, and never the deployed server's: one
// that cannot be made ends the run.
#[allow(clippy::expect_used)]
pub(in crate::world) mod wire;
pub use wire::{wire, WireReport};
#[cfg(test)]
mod zone_chases;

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
/// too. Before that, the same message from one still in its lobby.
fn handle(msg: protocol::world::ClientWorldMsg) {
    let mut server = renet::RenetServer::new(super::connection_config());
    server.add_connection(CLIENT);
    handle_in_the_lobby(&mut server, msg.clone());
    let mut conn = PerConnection::from_spawn(spawn(), Instant::now());
    conn.in_world = true;
    conn.is_gm = true;
    let _ = handlers::handle_message(&mut server, &mut conn, CLIENT, msg, Instant::now());
}

/// The same message from a client that has connected and not entered the
/// world. All it can do is come in or go: anything else is nothing at all, no
/// intent for the tick and nothing about the character changed.
fn handle_in_the_lobby(server: &mut renet::RenetServer, msg: protocol::world::ClientWorldMsg) {
    use protocol::world::ClientWorldMsg as Msg;
    if matches!(
        msg,
        Msg::Connect { .. } | Msg::EnterWorld | Msg::Heartbeat | Msg::Disconnect
    ) {
        return;
    }
    let mut conn = PerConnection::from_spawn(spawn(), Instant::now());
    conn.ready = true;
    conn.is_gm = true;
    let what = |c: &PerConnection| {
        format!(
            "{:?}",
            (
                (c.pos, c.yaw, c.is_sitting, c.crouching, c.current_target),
                (&c.cast_spell_name, c.cast_set_at, c.cast_start_pos),
                (c.pvp_override_on, c.autosplit, c.hp, c.mp, c.stamina),
            )
        )
    };
    let before = what(&conn);
    let sent = format!("{msg:?}");
    let out = handlers::handle_message(server, &mut conn, CLIENT, msg, Instant::now());
    assert!(
        matches!(out, handlers::Outcome::Continue) && what(&conn) == before,
        "{sent} from the lobby: {before} before, {} after",
        what(&conn)
    );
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

// ---------------------------------------------------------------------------
// The walk: one body's movement step under random input.
//
// The Move handler only stores a direction; the step that takes it
// (tick/movement.rs) is where a body is moved, so it is where a client could
// be let off the map, through a wall, up a cliff, or down one unhurt. A walk
// builds a small ground from the input's bytes (shelves, hills, cliffs, with
// solids standing on it and at its edge), stands a GM on it as a login would,
// then plays ticks: Moves through the real handler (any direction a client
// could put on the wire), silences, flight on and off, flings, a death and a
// respawn, a dropped link. Half the grounds lie partly under still water, so
// the bodies wade, float, dive, climb out, fall in and run out of air too.
// Every tick is held to the rules in `Walk::tick`. A failed assertion is the
// finding.
// ---------------------------------------------------------------------------

/// The most ticks one walk plays (twelve seconds of the world).
const MAX_WALK_TICKS: u32 = 240;
/// Slack on a height or a distance compared as floats.
const WALK_EPS: f32 = 0.001;

/// What a walk counted, for the soak's own check that it went where the rules
/// bite.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct WalkReport {
    /// Ticks played.
    pub ticks: usize,
    /// Ticks a body on the ground moved.
    pub steps: usize,
    /// Steps the slope rule refused.
    pub refused: usize,
    /// Moving ticks that ended on the plate's very edge.
    pub at_edge: usize,
    /// Moving ticks on the ground that ended touching a solid.
    pub beside_solid: usize,
    /// Ticks begun in the air.
    pub airborne: usize,
    /// Landings that cost hit points.
    pub hard_landings: usize,
    /// Ticks in flight.
    pub flown: usize,
    /// Ticks a dead body lay where it died.
    pub dead: usize,
    /// Ticks begun in swimming-depth water.
    pub swum: usize,
    /// Ticks that ended with the body's head under water.
    pub under: usize,
    /// Swimming ticks a river's current carried the body.
    pub carried: usize,
    /// Steps on foot that ended afloat.
    pub waded_in: usize,
    /// Of those, steps that came in across the open edge of a water's reach
    /// (only a random ground has one), whose lift is not judged.
    pub over_an_open_edge: usize,
    /// Ticks a swimmer left the water for the ground.
    pub climbed_out: usize,
    /// Falls that deep water caught.
    pub caught: usize,
    /// Times a body out of air was hurt.
    pub drowned: usize,
    /// Jumps the server took.
    pub jumped: usize,
    /// Ticks that ended with the body standing on a standable top.
    pub on_top: usize,
    /// Ticks that ended with a deck or an arch over the body's head.
    pub under_a_top: usize,
    /// Times a door was opened or shut.
    pub doors_worked: usize,
    /// Times a door was left open for the body in its doorway.
    pub doors_waited: usize,
    /// Ticks that ended with the living body in an open doorway.
    pub in_a_doorway: usize,
    /// Ticks that ended with the body held up by a top under its rim alone.
    pub held_by_its_rim: usize,
    /// Ticks begun with no room, by a body that had some before.
    pub squeezed: usize,
}

impl std::ops::AddAssign for WalkReport {
    fn add_assign(&mut self, o: Self) {
        self.ticks += o.ticks;
        self.steps += o.steps;
        self.refused += o.refused;
        self.at_edge += o.at_edge;
        self.beside_solid += o.beside_solid;
        self.airborne += o.airborne;
        self.hard_landings += o.hard_landings;
        self.flown += o.flown;
        self.dead += o.dead;
        self.swum += o.swum;
        self.under += o.under;
        self.carried += o.carried;
        self.waded_in += o.waded_in;
        self.over_an_open_edge += o.over_an_open_edge;
        self.climbed_out += o.climbed_out;
        self.caught += o.caught;
        self.drowned += o.drowned;
        self.jumped += o.jumped;
        self.on_top += o.on_top;
        self.under_a_top += o.under_a_top;
        self.doors_worked += o.doors_worked;
        self.doors_waited += o.doors_waited;
        self.in_a_doorway += o.in_a_doorway;
        self.held_by_its_rim += o.held_by_its_rim;
        self.squeezed += o.squeezed;
    }
}

/// What the walk's own bookkeeping knows of a fall in progress: the height it
/// began at and whether it costs anything. Kept apart from the server's
/// `Vertical`, so a fall the server forgot, shortened or forgave shows.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FallBook {
    from_y: f32,
    harmless: bool,
}

/// The design's cost of a landing (docs/design/server_fall_damage.md, as
/// changed 2026-12-01): nothing up to the safe drop, then 0.15 times the
/// square of the metres past it, never less than a point once it hurts. The
/// faller's hit points do not enter it. Written out again here, not called
/// from `fall`, so a change to one that the other does not share shows.
fn landing_cost(drop: f32) -> f32 {
    let past = drop - fall::SAFE_DROP;
    if past <= 0.0 {
        return 0.0;
    }
    (0.15 * past * past).round().max(1.0)
}

// The water's numbers as the design has them (the client repo's
// docs/design/water_and_swimming.md), written out again here and not read
// from `water`, for the same reason.
/// How far under the surface a floating body's feet ride.
const DRAFT: f32 = 1.3;
/// Water at least this deep catches a fall.
const CUSHION: f32 = 2.0;
/// Feet this far under the floating height put the head under.
const HEAD_UNDER: f32 = 0.3;
/// Ground this little above a swimmer is no rise.
const SWIM_STEP_UP: f32 = 0.02;

// Standing on scenery (the client repo's docs/design/standing_on_scenery.md),
// written out again here and not read from `obstacles` or `terrain`.
/// How far up a body on foot steps onto a standable top.
const STEP: f32 = 0.5;
/// How near its feet a top must be for a body to be standing on it.
const ON_TOP: f32 = 0.02;
/// Half the obstacle file's millimetre, for a top exactly a step up.
const STEP_SLACK: f32 = 0.0005;
/// A jump's upward speed, m/s.
const JUMP: f32 = 7.0;
/// Feet this far over the floating height still count as in the water (the
/// movement step's slack for the last step down a bank).
const SWIM_ENTER: f32 = 0.05;

/// The ground's solids as they stand now, one by one: every prism but the
/// leaves of doors that stand open. A door's number is its place among the
/// door prisms.
fn solids_now(terrain: &Terrain) -> Vec<Prism> {
    let obstacles = terrain.obstacles();
    let mut door = 0;
    (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .filter(|p| {
            if p.flags & FLAG_DOOR == 0 {
                return true;
            }
            door += 1;
            !obstacles.is_open(door - 1)
        })
        .collect()
}

/// The tops of the standable solids whose outlines hold `(x, z)` (the edge
/// included), read from the prisms one by one.
fn tops_over(terrain: &Terrain, x: f32, z: f32) -> Vec<f32> {
    solids_now(terrain)
        .into_iter()
        .filter(|p| p.flags & FLAG_STAND != 0 && holds(&p.corners, x, z))
        .map(|p| p.top)
        .collect()
}

/// The undersides of the walk solids whose outlines hold `(x, z)`.
fn bases_over(terrain: &Terrain, x: f32, z: f32) -> Vec<f32> {
    solids_now(terrain)
        .into_iter()
        .filter(|p| p.flags & FLAG_WALK != 0 && holds(&p.corners, x, z))
        .map(|p| p.base)
        .collect()
}

/// The undersides of the walk solids over any part of a body at `(x, z)`.
fn bases_over_its_rim(terrain: &Terrain, x: f32, z: f32) -> Vec<f32> {
    solids_now(terrain)
        .into_iter()
        .filter(|p| p.flags & FLAG_WALK != 0)
        .filter(|p| rim_over(&p.corners, x, z, BODY_RADIUS + FREE_SLACK))
        .map(|p| p.base)
        .collect()
}

/// The first solid that is a wall to a body all the way from `a` to `b` (its
/// top more than a step over its feet at both, its underside below its head)
/// and that the straight line between them goes through, begun outside it.
fn wall_between(terrain: &Terrain, a: Vec3f, b: Vec3f) -> Option<Prism> {
    let (feet, head) = (a.y.max(b.y), a.y.min(b.y) + BODY_HEIGHT);
    solids_now(terrain).into_iter().find(|p| {
        if p.flags & FLAG_WALK == 0
            || p.top <= feet + STEP + ON_TOP
            || p.base >= head - ON_TOP
            || holds(&p.corners, a.x, a.z)
        {
            return false;
        }
        // The part of the line inside every edge of the outline.
        let (mut t0, mut t1) = (0.0f32, 1.0f32);
        let n = p.corners.len();
        for k in 0..n {
            let (c, d) = (p.corners[k], p.corners[(k + 1) % n]);
            let out = |v: Vec3f| (v.x - c.x) * (d.z - c.z) - (v.z - c.z) * (d.x - c.x);
            let (oa, ob) = (out(a), out(b));
            if oa > 0.0 && ob > 0.0 {
                return false;
            }
            if oa > 0.0 {
                t0 = t0.max(oa / (oa - ob));
            } else if ob > 0.0 {
                t1 = t1.min(oa / (oa - ob));
            }
        }
        t0 < t1
    })
}

/// Whether a counter-clockwise convex outline holds a point, its edge included.
fn holds(corners: &[P2], x: f32, z: f32) -> bool {
    let n = corners.len();
    (0..n).all(|k| {
        let (a, b) = (corners[k], corners[(k + 1) % n]);
        (x - a.x) * (b.z - a.z) - (z - a.z) * (b.x - a.x) <= 0.0
    })
}

/// The floor under `(x, z)` for feet at `feet` stepping up `up`: the ground,
/// or a higher standable top no more than `up` over the feet.
fn floor_at(terrain: &Terrain, x: f32, z: f32, feet: f32, up: f32) -> f32 {
    let ground = terrain.ground(x, z);
    tops_over(terrain, x, z)
        .into_iter()
        .filter(|t| *t <= feet + up && *t > ground)
        .fold(ground, f32::max)
}

/// The floor for a body's whole width: the lowest it fits all the way down to, of
/// `floor_at` under its middle and the higher tops its rim is over; the highest of
/// those where it fits down to none. (A top no more than a step over a floor is no
/// wall to a body there.) Down to a floor it fits on standing, too: a top a hair
/// more than a step over that floor is a wall to the body on its feet there, and
/// none to it on its way down (the fuzzer's find of 2026-12-23).
fn body_floor_at(terrain: &Terrain, x: f32, z: f32, feet: f32, up: f32) -> f32 {
    let floor = floor_at(terrain, x, z, feet, up);
    let tops_within = |reach: f32| -> Vec<f32> {
        let mut tops: Vec<f32> = solids_now(terrain)
            .into_iter()
            .filter(|p| p.flags & FLAG_STAND != 0 && p.top > floor + STEP && p.top <= feet + up)
            .filter(|p| rim_over(&p.corners, x, z, reach))
            .map(|p| p.top)
            .collect();
        tops.sort_unstable_by(|a, b| b.total_cmp(a));
        tops
    };
    let rim = tops_within(BODY_RADIUS);
    let Some(&highest) = rim.first() else {
        return floor;
    };
    // Whether it fits from its own height down to the first top that comes into
    // its way, from there to the next, and so down to `to`.
    let mut levels = tops_within(2.0 * BODY_RADIUS);
    levels.retain(|h| *h <= feet + STEP_SLACK);
    let open_down_to = |to: f32| {
        let mut heights = vec![feet.max(to)];
        heights.extend(levels.iter().copied().filter(|h| *h > to + STEP));
        heights.push(to);
        let on_the_way = |feet: f32| Span {
            up: if to + STEP > feet {
                to + STEP + STEP_SLACK - feet
            } else {
                0.0
            },
            ..Span::in_air(feet)
        };
        let standing = Span {
            up: STEP,
            ..Span::in_air(to)
        };
        heights.windows(2).enumerate().all(|(i, pair)| {
            let from = if i == 0 { pair[0] } else { pair[0] - 0.001 };
            fits(terrain, x, z, on_the_way(from), pair[1], to)
        }) && fits(terrain, x, z, standing, to, to)
    };
    if open_down_to(floor) {
        return floor;
    }
    let lowest = rim.into_iter().rev().find(|top| open_down_to(*top));
    lowest.unwrap_or(highest)
}

/// The floor a body comes to, in the air or by a step: `body_floor_at`, asked
/// from its feet, and then from each floor that gives, for as long as a body
/// standing on that floor would be let down from it. A body comes to rest only
/// where it rests. (Headed for the ground it can be stopped by the side of a
/// top that one headed for a tread under it steps over; on that tread the top
/// is no wall to it, and it has room to go on down. It landed on the tread for
/// one tick, and a step set it down on one: the fuzzer's finds of 2026-12-24.)
fn landing_floor_at(terrain: &Terrain, x: f32, z: f32, feet: f32, up: f32) -> f32 {
    let mut floor = body_floor_at(terrain, x, z, feet, up);
    loop {
        let rests_on = body_floor_at(terrain, x, z, floor, ON_TOP);
        if rests_on >= floor - ON_TOP {
            return floor;
        }
        floor = rests_on;
    }
}

/// Whether a body filling `span` over `(x, z)`, on its way to `floor`, fits as far
/// down as `next`, or does after a push that leaves it on the plate and over ground
/// no higher than that or a step from `floor`, with its head under nothing. Of a
/// body that fits where it is, nothing more is asked: the rest is about where a
/// push leaves it. (Asked of one that had not moved, the head's room on a top it
/// would step onto there kept a body buried in a stair under a low deck a tread
/// higher than the server lets it rest; the fuzzer's find of 2026-12-24.)
fn fits(terrain: &Terrain, x: f32, z: f32, span: Span, next: f32, floor: f32) -> bool {
    let p = P2::new(x, z);
    let room = terrain.obstacles().room_at(p, BODY_RADIUS, span);
    room.is_some_and(|q| {
        if q == p {
            return true;
        }
        let stands = floor_at(terrain, q.x, q.z, floor, STEP);
        let down = Vec3f { x, y: floor, z };
        let there = Vec3f {
            x: q.x,
            y: stands,
            z: q.z,
        };
        terrain.ground(q.x, q.z) <= next.max(floor + STEP)
            && !terrain.leaves_plate(down, q.x, q.z)
            && !terrain.head_meets_underside(down, there)
    })
}

/// Whether a counter-clockwise convex outline comes within `reach` of `(x, z)`.
fn rim_over(corners: &[P2], x: f32, z: f32, reach: f32) -> bool {
    let n = corners.len();
    let near = reach - FREE_SLACK;
    holds(corners, x, z)
        || (0..n).any(|k| {
            let (a, b) = (corners[k], corners[(k + 1) % n]);
            let (ex, ez) = (b.x - a.x, b.z - a.z);
            let along = ((x - a.x) * ex + (z - a.z) * ez) / (ex * ex + ez * ez);
            let t = along.clamp(0.0, 1.0);
            let (gx, gz) = (x - (a.x + ex * t), z - (a.z + ez * t));
            gx * gx + gz * gz < near * near
        })
}

/// Whether a body with its feet at `y` over `(x, z)` stands on a standable top.
fn on_a_top(terrain: &Terrain, x: f32, z: f32, y: f32) -> bool {
    let ground = terrain.ground(x, z);
    tops_over(terrain, x, z)
        .into_iter()
        .any(|t| t > ground && (t - y).abs() <= ON_TOP)
}

/// The fastest a river's current may run, m/s.
const CURRENT_MAX: f32 = 1.3;

/// A swimmer's share of its run speed: 35% with no Swimming skill, 70% at 200.
fn swim_share(skill: i32) -> f32 {
    0.40 + 0.30 * skill.clamp(0, 200) as f32 / 200.0
}

/// The seconds of air a body holds: 30 with no Swimming skill, 90 at 200.
fn air_full(skill: i32) -> f32 {
    30.0 + 60.0 * skill.clamp(0, 200) as f32 / 200.0
}

/// What the drowning costs the `step`th time since the body last breathed:
/// 10, then double each time.
fn drowning_cost(step: u32) -> f32 {
    10.0 * 2f32.powi(step.min(24) as i32)
}

/// A small ground: a grid of two to six cells a side, shaped one of seven ways
/// (a shelf, gentle ground, hills with faces among them, cliffs and terraces,
/// anything at all, steps, a bank), raised over a floor it may dip under. The origin
/// and the cell are multiples that add up exactly, as every ground in use
/// does (`Terrain::clamp_to_plate`'s note).
fn draw_ground(u: &mut arbitrary::Unstructured) -> arbitrary::Result<Terrain> {
    let grid = u.int_in_range(2..=6usize)?;
    let cell = *u.choose(&[0.5f32, 1.0, 2.0, 4.0, 5.0, 10.0])?;
    let ox = cell * f32::from(u.int_in_range(-8..=8i8)?);
    let oz = cell * f32::from(u.int_in_range(-8..=8i8)?);
    let oy = *u.choose(&[0.0f32, 0.0, -3.0, 12.5])?;
    let floor = oy + *u.choose(&[0.0f32, 0.0, -2.0, 1.5])?;
    let style = u.int_in_range(0..=6u8)?;
    let base = f32::from(u.int_in_range(0..=40u8)?) * 0.5;
    // A bank's grade: 6, 14, 24 and 42 degrees, and 56, which a body may
    // climb and may not stand on.
    let bank = if style == 6 {
        *u.choose(&[0.1f32, 0.25, 0.45, 0.9, 1.5])?
    } else {
        0.0
    };
    let count = (grid + 1) * (grid + 1);
    let mut heights = Vec::with_capacity(count);
    for i in 0..count {
        heights.push(match style {
            0 => base,
            // Up to 22 degrees between neighbours.
            1 => base + f32::from(u.int_in_range(0..=8u8)?) * cell * 0.05,
            // Up to 58: floors, and faces where two rises meet.
            2 => base + f32::from(u.int_in_range(0..=8u8)?) * cell * 0.2,
            // Cliffs and terraces.
            3 => {
                if u.ratio(1u8, 3u8)? {
                    base + cell * f32::from(u.int_in_range(2..=12u8)?)
                } else {
                    base
                }
            }
            // Anything, some of it under the floor.
            4 => f32::from(u.int_in_range(-20..=120i16)?) * 0.5,
            // Steps of 37, 56 and 66 degrees: either side of both limits.
            5 => base + f32::from(u.int_in_range(0..=3u8)?) * cell * 0.75,
            // One even bank from side to side: with water on it, a shore to
            // wade in from and to climb out onto.
            _ => base + (i % (grid + 1)) as f32 * cell * bank,
        });
    }
    let terrain = Terrain::from_heights(grid, cell, [ox, oy, oz], floor, heights)
        .map_err(|_| arbitrary::Error::IncorrectFormat)?;
    let obstacles = draw_obstacles(u, &terrain)?;
    let terrain = terrain.with_obstacles(Arc::new(obstacles));
    Ok(match draw_water(u, &terrain)? {
        Some(waters) => {
            let terrain = terrain.with_waters(Arc::new(waters));
            let dry = tops_out_of_the_water(&terrain);
            terrain.with_obstacles(Arc::new(dry))
        }
        None => terrain,
    })
}

/// The ground's obstacles less every standable piece any part of which has
/// water over the ground under it reaching its underside: the content rule
/// (no standable top stands in the water) the terrain author's report holds
/// the zone to.
fn tops_out_of_the_water(terrain: &Terrain) -> Obstacles {
    let obstacles = terrain.obstacles();
    let kept: Vec<Prism> = (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .filter(|p| {
            if p.flags & FLAG_STAND == 0 {
                return true;
            }
            let (x0, x1) = p
                .corners
                .iter()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), c| {
                    (a.min(c.x), b.max(c.x))
                });
            let (z0, z1) = p
                .corners
                .iter()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), c| {
                    (a.min(c.z), b.max(c.z))
                });
            let steps = 16;
            !(0..=steps).any(|i| {
                (0..=steps).any(|k| {
                    let x = x0 + (x1 - x0) * i as f32 / steps as f32;
                    let z = z0 + (z1 - z0) * k as f32 / steps as f32;
                    terrain
                        .water_level(x, z)
                        .is_some_and(|level| level >= p.base)
                })
            })
        })
        .collect();
    Obstacles::from_prisms(&kept).unwrap_or_else(|_| Obstacles::empty())
}

/// Half the grounds lie partly under one still water: a level over all the
/// ground lower than it, reaching well past the plate, so it has no edge but
/// its own shores (a real lake is closed by its banks; the terrain author's
/// report fails one that is not). The level is set a depth over the lowest
/// ground (water to wade, water to swim that is too shallow to catch a fall,
/// deep water) or part of the way up the ground's own relief, which puts a
/// shore on the plate.
fn draw_water(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
) -> arbitrary::Result<Option<Waters>> {
    if !u.ratio(1u8, 2u8)? {
        return Ok(None);
    }
    let (min_x, min_z) = terrain.min_corner();
    let grid = terrain.grid_size();
    let cell = terrain.cell_size();
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    for iz in 0..=grid {
        for ix in 0..=grid {
            let (x, z) = (min_x + ix as f32 * cell, min_z + iz as f32 * cell);
            low = low.min(terrain.ground(x, z));
            high = high.max(terrain.ground(x, z));
        }
    }
    let depth = if u.ratio(1u8, 2u8)? {
        *u.choose(&[0.6f32, 1.2, 1.6, 1.9, 2.4, 3.5, 6.0, 12.0])?
    } else {
        (high - low) * *u.choose(&[0.25f32, 0.5, 0.75])?
    };
    let extent = grid as f32 * cell;
    let water = Water {
        name: "the soak's water".into(),
        center: [min_x + extent * 0.5, min_z + extent * 0.5],
        level: low + depth,
        radius: extent * 4.0 + 100.0,
    };
    let waters = Waters::new(vec![water]).map_err(|_| arbitrary::Error::IncorrectFormat)?;
    // Half the watered grounds have a river across them too, running down
    // into the still water: straight from one edge of the plate to the
    // other at any heading, its surface falling to the water's level, its
    // current anywhere from none to the fastest there may be.
    if !u.ratio(1u8, 2u8)? {
        return Ok(Some(waters));
    }
    let heading = f32::from(u.int_in_range(0..=15u8)?) * std::f32::consts::TAU / 16.0;
    let (cx, cz) = (min_x + extent * 0.5, min_z + extent * 0.5);
    let (hx, hz) = (heading.cos() * extent * 0.6, heading.sin() * extent * 0.6);
    let mouth_level = low + depth;
    let rise = *u.choose(&[0.0f32, 0.5, 2.0, 6.0])?;
    let speed = |u: &mut arbitrary::Unstructured| -> arbitrary::Result<f32> {
        Ok(*u.choose(&[0.0f32, 0.4, 0.8, 1.2, CURRENT_MAX])?)
    };
    let river = River {
        name: "the soak's river".into(),
        width: *u.choose(&[20.0f32, 24.0, 30.0, 40.0])?,
        points: vec![
            RiverPoint {
                at: [cx - hx, cz - hz],
                level: mouth_level + rise,
                speed: speed(u)?,
            },
            RiverPoint {
                at: [cx, cz],
                level: mouth_level + rise * 0.5,
                speed: speed(u)?,
            },
            RiverPoint {
                at: [cx + hx, cz + hz],
                level: mouth_level,
                speed: speed(u)?,
            },
        ],
    };
    waters
        .with_rivers(vec![river])
        .map(Some)
        .map_err(|_| arbitrary::Error::IncorrectFormat)
}

/// A river's current where a body is, as the design has it (the client
/// repo's docs/design/rivers_and_currents.md), worked out again here from
/// the river's points and not read from `water`: the nearest point of the
/// line within the reach (2.25 half widths) whose level stands over the
/// ground, and there the speed mid-stream down the line, falling away as one
/// less the square of the distance over the half width, to nothing at the
/// bank.
fn current_here(terrain: &Terrain, x: f32, z: f32) -> (f32, f32) {
    let ground = terrain.ground(x, z);
    let mut best: Option<(f32, f32, (f32, f32), f32)> = None;
    for r in terrain.waters().rivers() {
        let half = r.width * 0.5;
        for pair in r.points.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let (abx, abz) = (b.at[0] - a.at[0], b.at[1] - a.at[1]);
            let len_sq = abx * abx + abz * abz;
            let t = (((x - a.at[0]) * abx + (z - a.at[1]) * abz) / len_sq).clamp(0.0, 1.0);
            let off = ((x - a.at[0] - abx * t).powi(2) + (z - a.at[1] - abz * t).powi(2)).sqrt();
            let level = a.level + (b.level - a.level) * t;
            if off <= half * 2.25 && ground < level && best.is_none_or(|(o, ..)| off < o) {
                let len = len_sq.sqrt();
                best = Some((
                    off,
                    half,
                    (abx / len, abz / len),
                    a.speed + (b.speed - a.speed) * t,
                ));
            }
        }
    }
    match best {
        Some((off, half, (ux, uz), speed)) if off < half => {
            let push = speed * (1.0 - (off / half).powi(2));
            (ux * push, uz * push)
        }
        _ => (0.0, 0.0),
    }
}

/// A point on the ground's plate or just off it, in sixteenths of its width.
fn draw_point(u: &mut arbitrary::Unstructured, terrain: &Terrain) -> arbitrary::Result<(f32, f32)> {
    let (min_x, min_z) = terrain.min_corner();
    let extent = terrain.grid_size() as f32 * terrain.cell_size();
    let x = min_x + extent * f32::from(u.int_in_range(-2..=18i8)?) / 16.0;
    let z = min_z + extent * f32::from(u.int_in_range(-2..=18i8)?) / 16.0;
    Ok((x, z))
}

/// Where a walk begins: anywhere, or, on a ground with water, half the time
/// at the water's edge, where it is about as deep as a body's draft: the line
/// a walker crosses to float and a swimmer to stand. (Left to chance, one walk
/// in a hundred crossed it.)
fn draw_start(u: &mut arbitrary::Unstructured, terrain: &Terrain) -> arbitrary::Result<(f32, f32)> {
    let anywhere = draw_point(u, terrain)?;
    if terrain.waters().list().is_empty() || !u.ratio(1u8, 2u8)? {
        return Ok(anywhere);
    }
    let (min_x, min_z) = terrain.min_corner();
    let extent = terrain.grid_size() as f32 * terrain.cell_size();
    let mut shore = Vec::new();
    for iz in 0..=32u8 {
        for ix in 0..=32u8 {
            let x = min_x + extent * f32::from(ix) / 32.0;
            let z = min_z + extent * f32::from(iz) / 32.0;
            let depth = terrain
                .water_level(x, z)
                .map(|level| level - terrain.ground(x, z));
            if depth.is_some_and(|d| (d - DRAFT).abs() < 0.5) {
                shore.push((x, z));
            }
        }
    }
    if shore.is_empty() {
        return Ok(anywhere);
    }
    Ok(shore[u.choose_index(shore.len())?])
}

/// On a ground with a door in it, half the walks begin at one instead: before
/// it, behind it or in the doorway. (Left to chance, a walk in a hundred went
/// through one.)
fn draw_start_at_a_door(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
    start: (f32, f32),
) -> arbitrary::Result<(f32, f32)> {
    let doors = terrain.obstacles().door_count();
    if doors == 0 || !u.ratio(1u8, 2u8)? {
        return Ok(start);
    }
    let id = u.choose_index(doors)? as u16;
    let off = f32::from(u.int_in_range(-4..=4i8)?) * 0.25;
    Ok(terrain.obstacles().door(id).map_or(start, |d| {
        (
            d.middle.x + d.through.x * off,
            d.middle.z + d.through.z * off,
        )
    }))
}

/// Up to five solids, boxes and columns, anywhere on the plate and across its
/// edge.
fn draw_obstacles(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
) -> arbitrary::Result<Obstacles> {
    let count = *u.choose(&[0usize, 0, 1, 2, 3, 5])?;
    let mut prisms = Vec::with_capacity(count);
    for _ in 0..count {
        let (cx, cz) = draw_point(u, terrain)?;
        let size = f32::from(u.int_in_range(1..=12u8)?) * 0.25;
        let depth = f32::from(u.int_in_range(1..=12u8)?) * 0.25;
        let (x0, z0, x1, z1) = (cx - size, cz - depth, cx + size, cz + depth);
        match u.int_in_range(0..=5u8)? {
            // A column standing from under the ground, as before.
            0 | 1 => prisms.push(Prism::rect(x0, z0, x1, z1, 0.0, 3.0)),
            2 => prisms.push(Prism::round(
                cx,
                cz,
                size,
                u.int_in_range(3..=8usize)?,
                0.0,
                3.0,
            )),
            // A standable block: its top over the highest ground under it by a
            // step, a jump or more, its underside under the lowest.
            3 | 4 => {
                let (low, high) = ground_under(terrain, x0, z0, x1, z1);
                let rise = *u.choose(&[0.2f32, 0.45, 0.6, 1.0, 1.2, 1.6])?;
                let mut deck = Prism::rect(x0, z0, x1, z1, low - 1.0, high + rise);
                deck.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                prisms.push(deck);
            }
            // A bridge: a slab 0.3 m thick whose underside is a head over the
            // highest ground under it, or nearly.
            _ => {
                let (_, high) = ground_under(terrain, x0, z0, x1, z1);
                let under = *u.choose(&[2.05f32, 2.5, 4.0, 1.9])?;
                let mut slab = Prism::rect(x0, z0, x1, z1, high + under, high + under + 0.3);
                slab.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
                prisms.push(slab);
            }
        }
    }
    Ok(Obstacles::from_prisms(&prisms).unwrap_or_else(|_| Obstacles::empty()))
}

/// Fewer bytes than this left, and a ground gets no doors: the short inputs the
/// fuzzer found before there were doors (`mobs.rs`) build what they always did.
const DOOR_BYTES: usize = 32;

/// A wall standing on the ground with a door in it: 0.3 m thick and 3 m high,
/// the lintel over the leaf a floor like any other solid.
struct DoorWall {
    /// The middle of the doorway.
    at: (f32, f32),
    /// Half the doorway's width: a narrow door, or a gateway a cart goes
    /// through.
    way: f32,
    /// How much wall stands to either side of it.
    wings: f32,
    along_x: bool,
}

/// The ground's solids and these walls, less whatever then stands in water.
fn with_door_walls(terrain: &Terrain, walls: &[DoorWall]) -> Terrain {
    let obstacles = terrain.obstacles();
    let mut prisms: Vec<Prism> = (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .collect();
    for w in walls {
        let ((cx, cz), way, half) = (w.at, w.way, w.way + w.wings);
        let outline = |from: f32, to: f32| {
            if w.along_x {
                (cx + from, cz - 0.15, cx + to, cz + 0.15)
            } else {
                (cx - 0.15, cz + from, cx + 0.15, cz + to)
            }
        };
        let (x0, z0, x1, z1) = outline(-half, half);
        let (low, high) = ground_under(terrain, x0, z0, x1, z1);
        let (foot, head, top) = (low - 1.0, high + 2.3, high + 3.0);
        for (from, to, base) in [(-half, -way, foot), (way, half, foot), (-way, way, head)] {
            let (x0, z0, x1, z1) = outline(from, to);
            let mut wall = Prism::rect(x0, z0, x1, z1, base, top);
            wall.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            prisms.push(wall);
        }
        let (x0, z0, x1, z1) = outline(-way, way);
        prisms.push(Prism::door(x0, z0, x1, z1, foot, head));
    }
    let Ok(walled) = Obstacles::from_prisms(&prisms) else {
        return terrain.clone();
    };
    let walled = terrain.clone().with_obstacles(Arc::new(walled));
    let dry = tops_out_of_the_water(&walled);
    walled.with_obstacles(Arc::new(dry))
}

/// Half the grounds get a wall or two with a door in it, anywhere.
fn with_doors(u: &mut arbitrary::Unstructured, terrain: &Terrain) -> arbitrary::Result<Terrain> {
    if u.len() < DOOR_BYTES || !u.ratio(1u8, 2u8)? {
        return Ok(terrain.clone());
    }
    let mut walls = Vec::new();
    for _ in 0..u.int_in_range(1..=2u8)? {
        walls.push(DoorWall {
            at: draw_point(u, terrain)?,
            way: *u.choose(&[0.55f32, 0.55, 1.0, 1.7])?,
            wings: f32::from(u.int_in_range(1..=12u8)?) * 0.25,
            along_x: u.ratio(1u8, 2u8)?,
        });
    }
    Ok(with_door_walls(terrain, &walls))
}

/// Fewer bytes than this left, and a ground gets no close quarters.
const CLOSE_BYTES: usize = 32;

/// A third of the grounds get what a town's insides are made of, close about
/// the body: a flight of stairs between two walls, under a slab or not, or two
/// blocks with a gap between them that a body does not fit into. With it comes
/// a place on it for the walk to begin at, half the time. (A body that jumped
/// on a stair was put out through the wall of the house, and no walk ever met
/// a stair: 2026-12-23.)
fn with_close_quarters(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
) -> arbitrary::Result<(Terrain, Option<Vec3f>)> {
    if u.len() < CLOSE_BYTES || !u.ratio(1u8, 3u8)? {
        return Ok((terrain.clone(), None));
    }
    let (cx, cz) = draw_point(u, terrain)?;
    let along_x = u.ratio(1u8, 2u8)?;
    // A rectangle from (a0, b0) to (a1, b1), a along the thing and b across it.
    let rect = |a0: f32, b0: f32, a1: f32, b1: f32, base: f32, top: f32| {
        let mut p = if along_x {
            Prism::rect(cx + a0, cz + b0, cx + a1, cz + b1, base, top)
        } else {
            Prism::rect(cx + b0, cz + a0, cx + b1, cz + a1, base, top)
        };
        p.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        p
    };
    let at = |a: f32, y: f32| Vec3f {
        x: if along_x { cx + a } else { cx },
        y,
        z: if along_x { cz } else { cz + a },
    };
    let mut prisms = Vec::new();
    let on = if u.ratio(2u8, 3u8)? {
        // The town's stair: treads 0.205 deep and 0.166 high, 0.9 m wide or a
        // little more, a wall up either side.
        const GOING: f32 = 0.205;
        const RISER: f32 = 0.166;
        let treads = u.int_in_range(3..=12u8)?;
        let half = *u.choose(&[0.45f32, 0.5, 0.6])?;
        let long = f32::from(treads) * GOING;
        let (low, high) = ground_under(
            terrain,
            cx - long.max(half + 0.3),
            cz - long.max(half + 0.3),
            cx + long.max(half + 0.3),
            cz + long.max(half + 0.3),
        );
        let top = high + f32::from(treads) * RISER;
        for k in 0..treads {
            let a = f32::from(k) * GOING;
            let tread = high + f32::from(k + 1) * RISER;
            prisms.push(rect(a, -half, a + GOING, half, low - 1.0, tread));
        }
        for side in [-1.0f32, 1.0] {
            let (b0, b1) = (side * half, side * (half + 0.3));
            prisms.push(rect(
                -0.5,
                b0.min(b1),
                long + 1.0,
                b0.max(b1),
                low - 1.0,
                top + 3.0,
            ));
        }
        // What it comes up against: a wall, a landing, or nothing.
        match u.int_in_range(0..=2u8)? {
            0 => prisms.push(rect(long, -half, long + 0.3, half, low - 1.0, top + 3.0)),
            1 => prisms.push(rect(long, -half, long + 1.2, half, low - 1.0, top)),
            _ => {}
        }
        // A floor over it, with its underside a head over one of the treads.
        if u.ratio(1u8, 2u8)? {
            let under = high + f32::from(u.int_in_range(1..=treads)?) * RISER + 2.05;
            prisms.push(rect(-0.5, -half, long * 0.5, half, under, under + 0.22));
        }
        let k = u.int_in_range(0..=treads - 1)?;
        at(
            (f32::from(k) + 0.5) * GOING,
            high + f32::from(k + 1) * RISER,
        )
    } else {
        let gap = *u.choose(&[0.1f32, 0.3, 0.5, 0.7, 0.78])?;
        let (low, high) = ground_under(terrain, cx - 2.0, cz - 2.0, cx + 2.0, cz + 2.0);
        let tops = [
            *u.choose(&[0.3f32, 0.45, 0.6, 0.9])?,
            *u.choose(&[0.3f32, 0.6, 0.8, 1.1])?,
        ];
        prisms.push(rect(-1.5, -1.0, 0.0, 1.0, low - 1.0, high + tops[0]));
        prisms.push(rect(gap, -1.0, gap + 1.5, 1.0, low - 1.0, high + tops[1]));
        at(-0.5, high + tops[0])
    };
    let mut all: Vec<Prism> = (0..terrain.obstacles().len())
        .filter_map(|i| terrain.obstacles().prism(i))
        .collect();
    all.extend(prisms);
    let close = terrain.clone().with_obstacles(Arc::new(
        Obstacles::from_prisms(&all).unwrap_or_else(|_| Obstacles::empty()),
    ));
    let dry = tops_out_of_the_water(&close);
    let close = close.with_obstacles(Arc::new(dry));
    let begin = u.ratio(1u8, 2u8)? && close.deck_at(on.x, on.z, on.y).is_some();
    Ok((close, begin.then_some(on)))
}

/// Whether `at` stands in the doorway of a door that is open.
fn in_an_open_doorway(terrain: &Terrain, at: Vec3f) -> bool {
    let obstacles = terrain.obstacles();
    obstacles
        .open_doors()
        .into_iter()
        .any(|id| doorway_held(obstacles, id, &[Passer::standing(at)]))
}

/// The lowest and highest ground under a rectangle, read on a 0.25 m grid
/// with its corners.
fn ground_under(terrain: &Terrain, x0: f32, z0: f32, x1: f32, z1: f32) -> (f32, f32) {
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    let steps_x = ((x1 - x0) / 0.25).ceil().max(1.0) as usize;
    let steps_z = ((z1 - z0) / 0.25).ceil().max(1.0) as usize;
    for i in 0..=steps_x {
        for k in 0..=steps_z {
            let x = x0 + (x1 - x0) * i as f32 / steps_x as f32;
            let z = z0 + (z1 - z0) * k as f32 / steps_z as f32;
            let g = terrain.ground(x, z);
            low = low.min(g);
            high = high.max(g);
        }
    }
    (low, high)
}

/// A Move's direction: mostly one of sixteen ways round the compass at a run,
/// a walk or a creep; sometimes nothing, something huge, something with a
/// vertical in it, or any three floats at all.
fn draw_direction(u: &mut arbitrary::Unstructured) -> arbitrary::Result<Vec3> {
    Ok(match u.int_in_range(0..=19u8)? {
        0..=15 => {
            let angle = std::f32::consts::TAU * f32::from(u.int_in_range(0..=15u8)?) / 16.0;
            let length = *u.choose(&[1.0f32, 1.0, 1.0, 0.5, 0.05])?;
            // A dive or a rise with it some of the time: a swimmer's own to
            // use, and nothing to anyone on foot.
            let pitch = *u.choose(&[0.0f32, 0.0, 0.0, 0.0, 0.7, -0.7, 2.0, -2.0])?;
            Vec3 {
                x: angle.cos() * length,
                y: pitch,
                z: angle.sin() * length,
            }
        }
        16 => Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        17 => {
            let big = *u.choose(&[1.0e6f32, -1.0e6, 3.0e38, -3.0e38, 2.0, -2.0])?;
            Vec3 {
                x: big,
                y: 0.0,
                z: *u.choose(&[0.0f32, 1.0, -1.0e6, 3.0e38])?,
            }
        }
        18 => Vec3 {
            x: *u.choose(&[0.0f32, 1.0, -1.0])?,
            y: *u.choose(&[1.0f32, -1.0, 2.0, -2.0, 1.0e6])?,
            z: *u.choose(&[0.0f32, 1.0, -1.0])?,
        },
        _ => Vec3 {
            x: u.arbitrary()?,
            y: u.arbitrary()?,
            z: u.arbitrary()?,
        },
    })
}

/// A Move's facing and jump flag: any angle, now and then no number at all
/// (the handler drops that Move whole).
fn draw_facing(u: &mut arbitrary::Unstructured) -> arbitrary::Result<(f32, bool)> {
    let yaw = match u.int_in_range(0..=9u8)? {
        0..=7 => f32::from(u.int_in_range(-64..=64i8)?) * 0.1,
        8 => *u.choose(&[1.0e30f32, -1.0e30, f32::NAN, f32::INFINITY])?,
        _ => u.arbitrary()?,
    };
    Ok((yaw, u.ratio(1u8, 8u8)?))
}

fn draw_fly_line(u: &mut arbitrary::Unstructured) -> arbitrary::Result<String> {
    Ok(u.choose(&[
        "fly",
        "fly 1",
        "fly 25",
        "fly 100",
        "fly 7.5",
        "fly 60",
        "fly 0",
        "fly 1e9",
        "fly nan",
        "fly -3",
        "fly inf",
        " fly  12 ",
    ])?
    .to_string())
}

fn draw_fling_height(u: &mut arbitrary::Unstructured) -> arbitrary::Result<f32> {
    Ok(match u.int_in_range(0..=9u8)? {
        // Mostly inside the safe drop and the lethal one, either side of each.
        0..=6 => f32::from(u.int_in_range(1..=100u8)?) * 0.5,
        7 => f32::from(u.int_in_range(40..=100u8)?),
        8 => *u.choose(&[0.0f32, -5.0, 100.5, 1.0e9, f32::NAN, f32::INFINITY])?,
        _ => u.arbitrary()?,
    })
}

/// One body on one ground, and what the walk itself knows about it.
struct Walk {
    server: renet::RenetServer,
    conn: PerConnection,
    terrain: Terrain,
    started: Instant,
    tick: u32,
    sequence: u32,
    fall: Option<FallBook>,
    /// The body's Swimming skill: set at the start, never trained here.
    skill: i32,
    /// The walk's own book of the body's air, in seconds, and of its
    /// drowning: how often it has been hurt since it last breathed and how
    /// long since the last time. Kept apart from the server's, so air the
    /// server gave back under water or a hit it forgot shows.
    air: f32,
    drown_step: u32,
    drown_clock: f32,
    /// Whether the body has come to where it is on its own feet from a place
    /// it had room in. (A flight can end inside anything.)
    had_room: bool,
    /// Whether each tick is told as it begins: a walk played again by itself.
    told: bool,
    /// Whether a door has moved since the last tick: what held a body up by its
    /// rim beside the leaf may not any more.
    door_moved: bool,
    /// Where the last tick's step looked for a way out of a solid from
    /// (`Obstacles::way_out`) and was left by it, and how many times a door
    /// had moved by then.
    looked_from: Option<(f32, f32, f32, u32)>,
    report: WalkReport,
}

impl Walk {
    fn now(&self) -> Instant {
        self.started + TICK_DT * self.tick
    }

    /// Put the body somewhere as the server does (a login, a respawn): clear
    /// of every solid, on the ground, standing.
    fn place(&mut self, x: f32, z: f32) {
        self.place_at(Vec3f { x, y: 0.0, z });
    }

    fn place_at(&mut self, at: Vec3f) {
        let dest = self.terrain.obstacles().place(&self.terrain, at);
        self.conn.teleport_to(dest);
        self.fall = None;
        self.had_room = false;
    }

    /// The body as a tick finds it, and the solids within reach of it, their
    /// heights and corners from its feet.
    fn tell(&self) {
        let (at, way) = (self.conn.pos, self.conn.latest_direction);
        let floor = body_floor_at(&self.terrain, at.x, at.z, at.y, ON_TOP);
        println!(
            "tick {}: at {} {} {}, the floor at {floor}, the ground at {}, {:?}, going {} {}",
            self.tick,
            at.x,
            at.y,
            at.z,
            self.terrain.ground(at.x, at.z),
            self.conn.vertical,
            way.x,
            way.z,
        );
        for p in solids_now(&self.terrain) {
            let near = p.top > at.y - 2.5 && p.base < at.y + 2.5;
            if near && rim_over(&p.corners, at.x, at.z, 3.0 * BODY_RADIUS) {
                let corner = |c: &P2| format!("({:.3} {:.3})", c.x - at.x, c.z - at.z);
                let outline: Vec<String> = p.corners.iter().map(corner).collect();
                let (base, top) = (p.base - at.y, p.top - at.y);
                println!("    {base:.4} to {top:.4}: {}", outline.join(" "));
            }
        }
    }

    /// One client message through the real handler, and the two outcomes that
    /// put a body in the air applied as the tick's intake applies them.
    fn hear(&mut self, msg: ClientWorldMsg) {
        let now = self.now();
        let at = self.conn.pos;
        let stored = self.conn.latest_direction;
        let was_swimming = self.conn.swimming;
        let outcome = handlers::handle_message(&mut self.server, &mut self.conn, CLIENT, msg, now);
        // A direction the handler took: at most one length for anyone not in
        // flight, and a vertical only from a body the movement step has in
        // the water (a GM in flight is the other one that keeps its own).
        let taken = self.conn.latest_direction;
        if (taken.x, taken.y, taken.z) != (stored.x, stored.y, stored.z) && !self.conn.is_flying() {
            assert!(
                taken.length() <= 1.0 + 1e-5,
                "the handler stored a direction of {taken:?}"
            );
            assert!(
                was_swimming || taken.y == 0.0,
                "the handler kept a vertical from a body that is not swimming: {taken:?}"
            );
        }
        // The handler stores what was asked and moves nobody: a body moves
        // once a tick, in the movement step, however many Moves arrive.
        let pos = self.conn.pos;
        assert!(
            pos.x == at.x && pos.y == at.y && pos.z == at.z,
            "a message moved the body from {at:?} to {pos:?}"
        );
        let yaw = self.conn.yaw;
        assert!(
            (-std::f32::consts::PI..=std::f32::consts::PI).contains(&yaw),
            "a facing of {yaw}"
        );
        match outcome {
            handlers::Outcome::FlyIntent { speed, .. } => {
                apply_fly(
                    &mut self.server,
                    CLIENT,
                    &mut self.conn,
                    &self.terrain,
                    speed,
                );
                // In flight there is no fall; let go, the drop costs nothing.
                self.fall = match speed {
                    Some(_) => None,
                    None => Some(FallBook {
                        from_y: self.conn.pos.y,
                        harmless: true,
                    }),
                };
            }
            handlers::Outcome::DevFlingIntent { height, .. } => {
                assert!(
                    height.is_finite() && height > 0.0 && height <= handlers::MAX_FLING_HEIGHT,
                    "the handler passed a fling of {height}"
                );
                let falling = self.fall;
                apply_fling(
                    &mut self.server,
                    CLIENT,
                    &mut self.conn,
                    &self.terrain,
                    height,
                );
                // The fling's fall costs what it costs, from its top, or from
                // where a fall already under way began if that was higher.
                let top = self.conn.pos.y;
                self.fall = Some(FallBook {
                    from_y: falling.map_or(top, |f| f.from_y.max(top)),
                    harmless: false,
                });
            }
            _ => {}
        }
    }

    /// Work one of the ground's doors as the door step does (tick/doors.rs): a
    /// shut one opens; an open one shuts, unless the living body is in its
    /// doorway. Whatever it does, a body that stood free stands free after:
    /// a door never shuts on anyone.
    fn work_door(&mut self, pick: u16) {
        let obstacles = self.terrain.obstacles();
        let count = obstacles.door_count() as u16;
        if count == 0 {
            return;
        }
        let id = pick % count;
        let at = self.conn.pos;
        let solid_to_it =
            self.conn.hp > 0.0 && !self.conn.death_processed && !self.conn.is_flying();
        let feet = if self.conn.vertical.airborne || self.conn.swimming {
            Span::in_air(at.y)
        } else {
            Span::on_foot(at.y)
        };
        let free = obstacles.is_free_at(P2::of(at), BODY_RADIUS, feet);
        let open = !obstacles.is_open(id);
        // A body on top of the shut leaf (a GM's flight ended inside the wall
        // over it) keeps it shut: nothing else ever stands there.
        if open && !self.conn.vertical.airborne && on_a_top(&self.terrain, at.x, at.z, at.y) {
            obstacles.set_open(id, true);
            let held_up = on_a_top(&self.terrain, at.x, at.z, at.y);
            obstacles.set_open(id, false);
            if !held_up {
                return;
            }
        }
        if !open && solid_to_it && doorway_held(obstacles, id, &[Passer::standing(at)]) {
            self.report.doors_waited += 1;
            return;
        }
        assert!(obstacles.set_open(id, open), "door {id} did not move");
        self.door_moved = true;
        self.report.doors_worked += 1;
        if free && solid_to_it {
            assert!(
                obstacles.is_free_at(P2::of(at), BODY_RADIUS, feet),
                "door {id} shut on a body at {at:?}
on {:?}",
                self.terrain
            );
        }
    }

    fn send_move(&mut self, direction: Vec3, facing: (f32, bool), fresh_sequence: bool) {
        if fresh_sequence {
            self.sequence += 1;
        }
        self.hear(ClientWorldMsg::Move {
            sequence: self.sequence,
            direction,
            jumping: facing.1,
            yaw: facing.0,
            crouching: false,
            frame: protocol::world::MoveFrame::World,
        });
    }

    /// One tick of the movement step, held to its rules.
    ///
    /// Every body: its position is a number; one that stood on the plate is
    /// still on it; it is never under the ground; moving heals nobody.
    /// The dead lie still on the ground.
    /// A flier goes no further than its speed and boost, stays between the
    /// ground and the ceiling, and neither falls nor is hurt.
    /// On the ground: a body that touched no solid touches none after, goes
    /// no further than a run (and nowhere on no input), climbs nothing past
    /// the slope limit, follows the ground down only onto a floor and only as
    /// far as its snap, and otherwise has left the ground from the height it
    /// stood at.
    /// In the air: it never rises, never ends inside a solid, and its fall
    /// stays the fall the walk's own book has; it lands only on a floor, for
    /// exactly the design's cost of the height fallen (nothing, let go by
    /// `fly off`). Water deep enough catches it instead, where it met the
    /// water and for nothing; shallower water catches nothing.
    /// In the water: it stays between the bed and the floating height, goes
    /// no further than its Swimming skill's share of a run in any direction,
    /// is turned by solids and held by faces as on land, leaves only onto
    /// ground a walker could step onto, and a stroke hurts nobody.
    /// Its air: used a second a second with its head under and never
    /// otherwise, back ten times as fast with its head out; with none left it
    /// is hurt every two seconds, 10 and doubling, and by nothing else.
    fn tick(&mut self) {
        if self.told {
            self.tell();
        }
        let now = self.now();
        let terrain = &self.terrain;
        let obstacles = terrain.obstacles();
        let before = self.conn.pos;
        let hp_before = self.conn.hp;
        let vertical_before = self.conn.vertical;
        let flight_before = self.conn.flight;
        let dead = self.conn.hp <= 0.0 || self.conn.death_processed;
        let on_plate_before = terrain.on_plate(before.x, before.z);
        let heard = self.conn.linkdead_since.is_none()
            && self
                .conn
                .last_move_received
                .is_some_and(|t| now.duration_since(t) < STALE_MOVE_THRESHOLD);
        let dir = if heard {
            self.conn.latest_direction
        } else {
            Vec3f::ZERO
        };
        let run = (dir.x * dir.x + dir.z * dir.z).sqrt();
        let n = self.tick;
        let ground_before = terrain.ground(before.x, before.z);
        let float_before = terrain.float_height(before.x, before.z);
        // In the water: alive, not in flight or in the air, at or under the
        // floating height where the water is swimming depth.
        let swim_from = float_before.filter(|float| {
            !dead
                && flight_before.is_none()
                && !vertical_before.airborne
                && before.y <= *float + WALK_EPS
        });
        // A jump is taken from a body alive, on foot and standing on its
        // footing (the ground or a top), out of swimming depth, that asked
        // for one with a Move's rising `jumping` flag; and from no other.
        let wanted_jump = self.conn.jump_wanted;
        // The floor at its feet: a top as near as `ON_TOP` over them is one it
        // stands on, but no nearer than its head has room for. A top its head
        // would not fit on is not under the body: the body is in it. (A GM
        // who had flown into a rock was flung, in there, up to where a slab's
        // underside stopped his head, a centimetre short of the rock's top.
        // Counted as standing on that top, he was a free body, and every rule
        // for a free body was asked of one the server rightly let back down
        // into the rock: the fuzzer's find of 2026-12-24, the eighth of the
        // found walks.)
        let head_room = bases_over_its_rim(terrain, before.x, before.z)
            .into_iter()
            .filter(|base| *base >= before.y + BODY_HEIGHT - WALK_EPS)
            .fold(f32::INFINITY, f32::min)
            - (before.y + BODY_HEIGHT);
        let on_top = ON_TOP.min(head_room.max(0.0) + WALK_EPS);
        let floor_before = body_floor_at(terrain, before.x, before.z, before.y, on_top);
        let jumps = wanted_jump
            && !dead
            && flight_before.is_none()
            && !vertical_before.airborne
            && before.y - floor_before <= ON_TOP
            && float_before.is_none_or(|float| before.y > float + SWIM_ENTER);
        // What stands in the body's way this tick: in the water what meets it
        // from its feet up; on foot what is more than a step up; in the air
        // what is over its feet and more than a step over the floor under it.
        let in_air = !dead && flight_before.is_none() && (vertical_before.airborne || jumps);
        let air_up = (floor_before + STEP + STEP_SLACK - before.y).max(0.0);
        let span_before = if in_air {
            Span {
                up: air_up,
                ..Span::in_air(before.y)
            }
        } else if swim_from.is_some() {
            Span::in_air(before.y)
        } else {
            Span::on_foot(before.y)
        };
        let free_before = obstacles.is_free_at(P2::of(before), BODY_RADIUS, span_before);
        if self.had_room && !free_before {
            self.report.squeezed += 1;
        }

        // The state the tick begins in is itself held to rules.
        let booked = self.fall;
        assert_eq!(
            booked.is_some(),
            vertical_before.airborne,
            "tick {n}: is {before:?} falling? The server has {vertical_before:?}, the walk {booked:?}"
        );
        if let Some(book) = booked {
            assert!(
                book.from_y == vertical_before.from_y && book.harmless == vertical_before.harmless,
                "tick {n}: the fall is not the one that began ({vertical_before:?}, {book:?})"
            );
        }
        if !dead && flight_before.is_none() {
            assert!(
                self.conn.latest_direction.length() <= 1.0 + 1e-5,
                "tick {n}: not in flight with a stored direction of {:?}",
                self.conn.latest_direction
            );
            if !vertical_before.airborne {
                // Standing on the ground or a standable top (or held up by one
                // its rim is over), or in the water between the bed and the
                // floating height: nowhere else.
                let standing = (before.y - ground_before).abs() <= WALK_EPS
                    || on_a_top(terrain, before.x, before.z, before.y)
                    || (before.y - floor_before).abs() <= WALK_EPS
                    || self.door_moved;
                assert!(
                    standing || (swim_from.is_some() && before.y >= ground_before - WALK_EPS),
                    "tick {n}: a body at {before:?} is neither standing on the ground \
                     ({ground_before}) or a top nor in the water (floating height {float_before:?})"
                );
            }
        }

        let dt = TICK_DT.as_secs_f32();
        let trained_before = self.conn.swim_train_secs;
        let (current_x, current_z) = current_here(terrain, before.x, before.z);
        let drift = (current_x * current_x + current_z * current_z).sqrt() * dt;
        let looked = crate::world::obstacles::ways_out_looked_for();
        let refused = run_body_step(&mut self.server, CLIENT, &mut self.conn, terrain, now, dt);
        let looked = crate::world::obstacles::ways_out_looked_for() != looked;
        // A way out of a solid is looked for at a cost (up to the search's
        // allowance). Where the search gave the body back the spot it stood
        // on, it is not made again from there until a door moves: it finds
        // the same until something changes. (It was made on every tick for as
        // long as the body stood there, 3 ms of each on a ground of the
        // fuzzer's, 2026-12-24.) A search that found a way out is another
        // matter: it moved the body, and one put down on that spot again (a
        // respawn) is rightly found its way out again.
        let from = (before.x, before.y, before.z, obstacles.door_moves());
        assert!(
            !(looked && self.looked_from == Some(from)),
            "tick {n}: a way out of a solid was looked for twice from {before:?}, \
             where the first search left the body, and no door has moved since"
        );
        let after = self.conn.pos;
        let left_there = (after.x, after.y, after.z) == (before.x, before.y, before.z);
        self.looked_from = (looked && left_there).then_some(from);
        let hp = self.conn.hp;
        let vertical = self.conn.vertical;
        let moved = before.xz_distance_to(after);
        // Said only when a rule breaks: the tick, and the ground it broke on.
        let what = || {
            format!(
                "tick {n}: from {before:?} with {dir:?} to {after:?}
on {terrain:?}"
            )
        };

        assert!(
            after.x.is_finite() && after.y.is_finite() && after.z.is_finite(),
            "a position that is not a number, {}",
            what()
        );
        // The relay cues peers for the jumps the step marks taken, so the
        // mark is the jump this walk says the body takes, and no other.
        assert_eq!(
            std::mem::take(&mut self.conn.jump_taken),
            jumps,
            "the step's jump mark disagrees with the jump the body takes, {}",
            what()
        );
        if on_plate_before {
            assert!(
                terrain.on_plate(after.x, after.z),
                "a body left the plate it stood on, {}",
                what()
            );
        }
        // No step takes a body through a wall, nor does the push that gets it
        // out of what a step brought it against.
        if flight_before.is_some() || dead {
            self.had_room = false;
        } else if self.had_room {
            if let Some(wall) = wall_between(terrain, before, after) {
                panic!("a body went through {wall:?}, {}", what());
            }
        }
        let ground = terrain.ground(after.x, after.z);
        assert!(
            after.y >= ground - WALK_EPS,
            "a body under the ground ({ground}), {}",
            what()
        );
        assert!(
            hp <= hp_before,
            "moving healed {hp_before} to {hp}, {}",
            what()
        );
        let floor = fall::is_floor(terrain.gradient(after.x, after.z));
        let float_after = terrain.float_height(after.x, after.z);
        // Water deep enough to catch a fall there.
        let deep_after = terrain
            .water_level(after.x, after.z)
            .is_some_and(|level| level - ground >= CUSHION);
        let climb_limit = SLOPE_LIMIT_DEG.to_radians().tan() * (1.0 + SLOPE_SLACK);
        // Whether the ground where it is now is a face the step went up, which
        // no step may, on foot or out of the water. (One it goes down is a
        // cliff it has just come over the crest of, by a step that began lower
        // than that: a body on foot stands on it for the rest of this tick and
        // has left the ground in the next, whatever it asks for; the walker's
        // last branch has that.)
        let up_a_face = {
            let (gx, gz) = terrain.gradient(after.x, after.z);
            let up = gx * (after.x - before.x) + gz * (after.z - before.z);
            up > 1e-5 && (gx * gx + gz * gz).sqrt() > climb_limit + 1e-5
        };

        self.report.ticks += 1;
        if !dead && flight_before.is_none() && in_an_open_doorway(terrain, after) {
            self.report.in_a_doorway += 1;
        }
        if dead {
            self.report.dead += 1;
            let lies_on = floor_at(terrain, before.x, before.z, before.y, 0.0);
            assert!(
                after.x == before.x && after.z == before.z && after.y == lies_on,
                "the dead moved, or lie on nothing ({lies_on}), {}",
                what()
            );
            assert!(
                !vertical.airborne && self.conn.flight.is_none() && hp == hp_before,
                "the dead fall, fly or are hurt, {}",
                what()
            );
            self.fall = None;
        } else if let Some(flight) = flight_before {
            self.report.flown += 1;
            if on_plate_before {
                let reach = flight.speed * FLY_BOOST * dt;
                assert!(
                    moved <= reach * 1.0001 + WALK_EPS,
                    "a flier went {moved} m, further than its {reach}, {}",
                    what()
                );
            }
            assert!(
                after.y <= FLY_CEILING.max(ground) + WALK_EPS,
                "a flier above the ceiling, {}",
                what()
            );
            assert!(
                self.conn.flight.is_some_and(|f| f.ground_y == ground),
                "a flier stopped, or its saved ground is not {ground}: {:?}, {}",
                self.conn.flight,
                what()
            );
            assert!(
                vertical == fall::Vertical::default() && hp == hp_before,
                "a flier falls or is hurt, {}",
                what()
            );
        } else if vertical_before.airborne || jumps {
            self.report.airborne += 1;
            // The fall the tick plays: the one in progress, or a jump begun
            // this tick from where the body stood, going up at `JUMP`.
            let (book, vy) = if jumps {
                self.report.jumped += 1;
                (
                    Some(FallBook {
                        from_y: before.y,
                        harmless: false,
                    }),
                    JUMP,
                )
            } else {
                (booked, vertical_before.vy)
            };
            // The height the fall is measured from: the highest the body has
            // been since it left the ground (the top of a jump, not where it
            // left the ground).
            let apex = book.map_or(before.y, |b| b.from_y.max(before.y));
            // The floor it could come down on there: the ground, or a top that
            // was no wall to it; never one it is already under.
            let floor_y = landing_floor_at(terrain, after.x, after.z, before.y, air_up);
            // Up by its own speed, or onto a step it came over.
            assert!(
                after.y <= before.y + vy.max(0.0) * dt + WALK_EPS
                    || (after.y - floor_y).abs() <= WALK_EPS,
                "a body in the air rose past its own speed ({vy}), {}",
                what()
            );
            if after.y > before.y && free_before {
                // Its head never comes up into what hangs over it (a body
                // already in a solid is the solids' to put out; the fuzzer's
                // find of 2026-12-10: a GM's flight ended on a plate a deck
                // covered whole, with nowhere free to put it).
                for base in bases_over(terrain, after.x, after.z) {
                    if base >= before.y + BODY_HEIGHT - WALK_EPS {
                        assert!(
                            after.y + BODY_HEIGHT <= base + WALK_EPS,
                            "a rising body put its head into an underside at {base}, {}",
                            what()
                        );
                    }
                }
            }
            // (Or one it began under, inside its outline, with no room for its
            // head up there: a flight that ended in a step under a deck. Left
            // under it the body is a step's height short of that top, not a
            // hair: one stood on the top with an underside exactly its own
            // height over it comes to rest the last digit of a number lower,
            // and is on the top all the same; the fuzzer's find of 2026-12-24.)
            let under_a_step =
                body_floor_at(terrain, before.x, before.z, before.y, air_up) > floor_before;
            let floor_y = if under_a_step && moved == 0.0 && after.y < floor_y - WALK_EPS {
                floor_before
            } else {
                floor_y
            };
            let lands_on_a_top = floor_y > ground;
            if free_before {
                assert!(
                    obstacles.is_free_at(P2::of(after), BODY_RADIUS, span_before),
                    "a body in the air ended inside a solid, {}",
                    what()
                );
                // It goes no further than its step. (Down a face it meets it
                // slides as far as the face goes.)
                let step = RUN_SPEED * dt * run;
                let reach = RUN_SPEED * dt;
                let (x, z) = terrain.hold_to_plate(
                    before,
                    before.x + dir.x * reach,
                    before.z + dir.z * reach,
                );
                let low = before.y + vy.min(0.0) * dt - fall::GRAVITY * dt * dt;
                let meets_a_face =
                    terrain.ground(x, z) > low && !fall::is_floor(terrain.gradient(x, z));
                assert!(
                    meets_a_face || moved <= step * PIECE_STRETCH + 0.01,
                    "a body in the air went {moved} m on a step of {step}, {}",
                    what()
                );
            }
            assert!(
                after.y >= floor_y - WALK_EPS || !(free_before || self.had_room),
                "a body in the air fell through the floor under it ({floor_y}), {}",
                what()
            );
            // Deep water catches a fall, but not over a top that stands above
            // its floating height (a bridge over the water).
            let catches =
                deep_after && !(lands_on_a_top && float_after.is_some_and(|f| floor_y > f));
            if vertical.airborne {
                assert!(hp == hp_before, "hurt in the air, {}", what());
                assert!(
                    vertical.from_y == apex
                        && vertical.harmless == book.is_some_and(|b| b.harmless),
                    "the fall changed in the air ({vertical_before:?} to {vertical:?}, from {apex}), {}",
                    what()
                );
                assert!(
                    !(catches && float_after.is_some_and(|f| after.y < f - WALK_EPS)),
                    "a body fell on through deep water, {}",
                    what()
                );
                self.fall = Some(FallBook {
                    from_y: apex,
                    harmless: vertical.harmless,
                });
            } else if catches {
                // Deep water caught it: in the water where it met it (at the
                // floating height, or where it already was if lower), and for
                // nothing, whatever the fall.
                let float = float_after.unwrap_or(f32::NEG_INFINITY);
                assert!(
                    (after.y - before.y.min(float)).abs() <= WALK_EPS
                        && after.y >= ground - WALK_EPS,
                    "caught by the water, but not where it met it ({float}), {}",
                    what()
                );
                assert!(
                    hp == hp_before,
                    "the water charged {hp_before} to {hp} for a fall, {}",
                    what()
                );
                self.fall = None;
                self.report.caught += 1;
            } else {
                assert!(
                    (after.y - floor_y).abs() <= WALK_EPS && (lands_on_a_top || floor),
                    "landed on what is no floor, {}",
                    what()
                );
                let cost = match book {
                    Some(book) if !book.harmless => landing_cost((apex - after.y).max(0.0)),
                    _ => 0.0,
                };
                self.fall = None;
                assert!(
                    hp == (hp_before - cost).max(0.0),
                    "a landing that should cost {cost} took {hp_before} to {hp}, {}",
                    what()
                );
                if cost > 0.0 {
                    self.report.hard_landings += 1;
                }
            }
        } else if let Some(float_here) = swim_from {
            self.report.swum += 1;
            if drift > 0.0 {
                self.report.carried += 1;
            }
            let reach = RUN_SPEED * swim_share(self.skill) * dt;
            // The height the stroke starts from.
            let from_y = before.y.min(float_here);
            assert!(hp == hp_before, "hurt by a stroke, {}", what());
            // A river carries a swimmer its current's step as well as its
            // own stroke; it never trains the Swimming skill (only a stroke
            // does), and swimming with it is never faster than a run.
            if dir.length() == 0.0 {
                assert!(
                    self.conn.swim_train_secs <= trained_before,
                    "a swimmer with no stroke was trained ({trained_before} to {}), {}",
                    self.conn.swim_train_secs,
                    what()
                );
            }
            if free_before {
                assert!(
                    moved <= (reach * run + drift) * PIECE_STRETCH + 0.01,
                    "a swimmer went {moved} m on a stroke of {} and a current of {drift}, {}",
                    reach * run,
                    what()
                );
                assert!(
                    moved <= RUN_SPEED * dt * PIECE_STRETCH + 0.01,
                    "a swimmer went {moved} m in a tick, faster than a run, {}",
                    what()
                );
                if run == 0.0 {
                    // Carried by the current alone: no further than the
                    // current, give or take what the solids' rule allows a
                    // slide along one (each piece of a step may end
                    // `FREE_SLACK` twice over past its stretched length; the
                    // fuzzer's find of 2026-12-10, a 0.16 mm drift grazing a
                    // rock and put clear of it 0.26 mm further).
                    let pieces = (drift / SUBSTEP).floor() + 1.0;
                    assert!(
                        moved <= drift * PIECE_STRETCH + pieces * 2.0 * FREE_SLACK + 1e-4,
                        "a swimmer drifted {moved} m on no input with a current of {drift}, {}",
                        what()
                    );
                }
                assert!(
                    obstacles.is_free_at(P2::of(after), BODY_RADIUS, Span::in_air(before.y)),
                    "a swimmer swam into a solid, {}",
                    what()
                );
            }
            // Onto ground standing above where it swam: only by a step a
            // walker could take (the slope rule), never up a face. The ground
            // is what is measured, not the body, which may rise by its stroke
            // as well.
            let climbed = |what: &dyn Fn() -> String| {
                if free_before {
                    assert!(
                        ground - from_y <= moved * climb_limit + WALK_EPS,
                        "a swimmer climbed steeper than the slope limit, {}",
                        what()
                    );
                    assert!(!up_a_face, "a swimmer climbed onto a face, {}", what());
                }
            };
            if vertical.airborne {
                // Out of the water over an edge: a fall like any other, from
                // the height it swam at.
                assert!(
                    float_after.is_none(),
                    "in the air over water it could swim in, {}",
                    what()
                );
                assert!(
                    vertical.from_y == from_y && !vertical.harmless && after.y <= from_y + WALK_EPS,
                    "a swimmer left the water with the fall {vertical:?}, {}",
                    what()
                );
                self.fall = Some(FallBook {
                    from_y,
                    harmless: false,
                });
            } else if let Some(float_there) = float_after {
                // Still in the water: between the bed and the floating
                // height, and no further up or down than the stroke, unless
                // the bed it swam onto stands higher or the water is lower.
                assert!(
                    after.y >= ground - WALK_EPS && after.y <= float_there + WALK_EPS,
                    "a swimmer above the floating height ({float_there}) or under the bed \
                     ({ground}), {}",
                    what()
                );
                let up = reach * dir.y.max(0.0);
                let down = reach * (-dir.y).max(0.0);
                assert!(
                    after.y <= (from_y + up).max(ground) + WALK_EPS,
                    "a swimmer rose further than its stroke of {up}, {}",
                    what()
                );
                assert!(
                    after.y >= (from_y - down).min(float_there) - WALK_EPS,
                    "a swimmer sank further than its stroke of {down}, {}",
                    what()
                );
                if ground > from_y + SWIM_STEP_UP + WALK_EPS {
                    climbed(&what);
                }
            } else {
                // Out of swimming depth, onto the shallows or a bank: it
                // stands on the ground there, which it reached by a step up
                // the slope rule allows, a step so small it is no rise, or a
                // step down onto a floor within the floor's snap.
                assert!(
                    (after.y - ground).abs() <= WALK_EPS,
                    "a swimmer left the water and stands on nothing ({ground}), {}",
                    what()
                );
                if after.y > from_y + SWIM_STEP_UP + WALK_EPS {
                    climbed(&what);
                } else if after.y <= from_y {
                    assert!(floor, "a swimmer came out onto a face, {}", what());
                    assert!(
                        from_y - after.y
                            <= moved * fall::floor_tan() + fall::FLOOR_SNAP_LENGTH + WALK_EPS,
                        "a swimmer followed the ground down past its snap, {}",
                        what()
                    );
                }
                self.report.climbed_out += 1;
            }
        } else {
            let step = RUN_SPEED * dt * run;
            if free_before {
                assert!(
                    moved <= step * PIECE_STRETCH + 0.01,
                    "a body went {moved} m on a step of {step}, {}",
                    what()
                );
                if step == 0.0 {
                    assert!(moved == 0.0, "a body moved on no input, {}", what());
                }
                let feet = before.y.max(after.y);
                assert!(
                    obstacles.is_free_at(P2::of(after), BODY_RADIUS, Span::on_foot(feet)),
                    "a body walked into a solid, {}",
                    what()
                );
            }
            assert!(hp == hp_before, "hurt by a step, {}", what());
            assert!(
                !wanted_jump
                    || dead
                    || flight_before.is_some()
                    || before.y - floor_before > ON_TOP
                    || float_before.is_some_and(|float| before.y <= float + SWIM_ENTER),
                "a jump was asked for and not taken, {}",
                what()
            );
            if vertical.airborne {
                assert!(
                    vertical.from_y == before.y && !vertical.harmless,
                    "a body left the ground with the fall {vertical:?}, {}",
                    what()
                );
                assert!(
                    after.y <= before.y + WALK_EPS,
                    "a body left the ground upward, {}",
                    what()
                );
                self.fall = Some(FallBook {
                    from_y: before.y,
                    harmless: false,
                });
            } else if let Some(float_there) = float_after.filter(|f| after.y <= f + WALK_EPS) {
                // (A body on a deck over the water stands on the deck.)
                // Walked down a bank into swimming depth: afloat at the
                // floating height, and not lifted to it, but for what a
                // river's surface rose over the step (wading up a river into
                // deeper water floats the body under the higher surface
                // there, never over it), or as near it as an underside over it
                // lets its head.
                let held_under = after.y < float_there
                    && bases_over_its_rim(terrain, after.x, after.z)
                        .iter()
                        .any(|b| (b - BODY_HEIGHT - after.y).abs() <= WALK_EPS);
                assert!(
                    (after.y - float_there).abs() <= WALK_EPS || held_under,
                    "a body on foot in swimming depth is not afloat ({float_there}), {}",
                    what()
                );
                // The surface over each end of the step whatever the ground
                // there (a dry bank under a river's level still has the
                // river's surface over it). A step from outside every
                // water's reach crossed the reach's edge: where the ground
                // there lies under the surface that edge is open, a wall of
                // water a random ground can make and the zone cannot (the
                // compiled waters are held closed at their edges by
                // `every_compiled_water_is_deep_somewhere_and_closed_at_its_edge`
                // and its river twin; the fuzzer's find, 2026-12-09: a body
                // 20 m off a 2 m plate walked into a river standing 2 m over
                // the floor). The step is afloat as checked above, and the
                // lift is not judged.
                let waters = terrain.waters();
                let surface = |p: Vec3f| waters.level_over(p.x, p.z, f32::NEG_INFINITY);
                if let (Some(was), Some(is)) = (surface(before), surface(after)) {
                    let surface_rose = (is - was).max(0.0);
                    assert!(
                        after.y <= before.y + surface_rose + WALK_EPS,
                        "a step into the water lifted the body more than the surface rose ({surface_rose}), {}",
                        what()
                    );
                } else {
                    self.report.over_an_open_edge += 1;
                }
                self.report.waded_in += 1;
            } else {
                // It stands on its footing there: the ground, or a top no
                // more than a step over its feet, and one it rests on (a
                // footing it would be let down from in the next tick is none:
                // the body has left the ground instead, above).
                // (One with no room for its head up there keeps to the floor it
                // stood on; one that had no room at all was put somewhere, on
                // some footing.)
                let footing = landing_floor_at(terrain, after.x, after.z, before.y, STEP);
                let head_held = moved == 0.0
                    && (after.y - floor_before).abs() <= WALK_EPS
                    && bases_over_its_rim(terrain, after.x, after.z)
                        .iter()
                        .any(|b| (before.y..footing).contains(&(b - BODY_HEIGHT + WALK_EPS)));
                let put = !free_before && on_a_top(terrain, after.x, after.z, after.y);
                let footing = if head_held || put { after.y } else { footing };
                let onto_a_top = footing > ground;
                let off_a_top =
                    on_a_top(terrain, before.x, before.z, before.y) || floor_before > ground_before;
                assert!(
                    (after.y - footing).abs() <= WALK_EPS
                        || (!free_before && (after.y - ground).abs() <= WALK_EPS),
                    "a body on foot is not standing on its footing ({footing}), {}",
                    what()
                );
                // A body below a top within a step of its feet is lifted onto
                // it, a placement and not a step (a GM's flight ended in a
                // step's footprint, under a deck over the step).
                let on_its_footing =
                    (before.y - body_floor_at(terrain, before.x, before.z, before.y, STEP)).abs()
                        <= WALK_EPS;
                if after.y > before.y && free_before && on_its_footing {
                    // A step up a slope or onto a top never puts the head
                    // into an underside that cleared it before the step
                    // (the fuzzer's find of 2026-12-10: walking up a ramp
                    // under a deck, the head went 0.1 mm into it, and from
                    // there a jump no longer saw it as a ceiling). Exact, as
                    // the server's own check is: no tolerance hides the
                    // first fraction of a millimetre.
                    for base in bases_over(terrain, after.x, after.z) {
                        if base >= before.y + BODY_HEIGHT {
                            assert!(
                                after.y + BODY_HEIGHT <= base,
                                "a step up put the head into an underside at {base}, {}",
                                what()
                            );
                        }
                    }
                }
                if after.y > before.y && (onto_a_top || off_a_top) {
                    // Onto a top, or off one onto higher ground: a step up,
                    // and never onto a face (judged for a body that began
                    // free: one put out of a solid is placed, not stepped).
                    assert!(
                        !free_before || after.y - before.y <= STEP + WALK_EPS,
                        "a body stepped up {} m, {}",
                        after.y - before.y,
                        what()
                    );
                    if free_before && !onto_a_top {
                        assert!(
                            !up_a_face,
                            "a step off a top climbed onto a face, {}",
                            what()
                        );
                    }
                } else if after.y > before.y {
                    if free_before {
                        assert!(
                            after.y - before.y <= moved * climb_limit + WALK_EPS,
                            "a step climbed steeper than the slope limit, {}",
                            what()
                        );
                        assert!(!up_a_face, "a step climbed onto a face, {}", what());
                    }
                } else {
                    assert!(onto_a_top || floor, "a body stands on a face, {}", what());
                    assert!(
                        before.y - after.y
                            <= moved * fall::floor_tan() + fall::FLOOR_SNAP_LENGTH + WALK_EPS,
                        "a body followed the ground down past its snap, {}",
                        what()
                    );
                }
            }
            if moved > 0.0 {
                self.report.steps += 1;
                if !obstacles.is_free(P2::of(after), BODY_RADIUS + 0.02) {
                    self.report.beside_solid += 1;
                }
            }
            if refused {
                self.report.refused += 1;
            }
        }
        let on_foot = !dead
            && flight_before.is_none()
            && !self.conn.vertical.airborne
            && float_after.is_none_or(|float| after.y > float + WALK_EPS);
        if !self.conn.vertical.airborne && on_a_top(terrain, after.x, after.z, after.y) {
            self.report.on_top += 1;
        } else if on_foot && after.y > ground + ON_TOP {
            self.report.held_by_its_rim += 1;
        }
        // In the water, or wading in, its head never comes up into what hung over
        // it (on foot and in the air, above).
        if free_before && (swim_from.is_some() || self.conn.swimming) {
            let into = solids_now(terrain).into_iter().find(|p| {
                p.flags & FLAG_WALK != 0
                    && p.base >= before.y + BODY_HEIGHT
                    && after.y + BODY_HEIGHT > p.base + WALK_EPS
                    && rim_over(&p.corners, after.x, after.z, BODY_RADIUS)
            });
            assert!(
                into.is_none(),
                "a body in the water put its head into the underside of {into:?}, {}",
                what()
            );
        }
        // Whatever it came to, on foot or through the air, it has room there,
        // or gets it by a push off what its rim is over.
        if free_before && swim_from.is_none() && (on_foot || self.conn.vertical.airborne) {
            let floor_after = body_floor_at(terrain, after.x, after.z, after.y, ON_TOP);
            let span_after = if on_foot {
                Span::on_foot(after.y)
            } else {
                Span::over_floor(after.y, floor_after)
            };
            assert!(
                obstacles
                    .room_at(P2::of(after), BODY_RADIUS, span_after)
                    .is_some(),
                "a body came to where it has no room, {}",
                what()
            );
        }
        // (Asked as a body on foot, the least that is ever in its way. At the
        // plate's edge the edge holds a body too, and what stands across it
        // can leave it nowhere to go; off the plate nothing is held.)
        self.had_room = !dead
            && flight_before.is_none()
            && (self.had_room
                || obstacles.is_free_at(P2::of(after), BODY_RADIUS, Span::on_foot(after.y)))
            && [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)]
                .iter()
                .all(|(dx, dz)| {
                    let width = 2.0 * BODY_RADIUS + 0.02;
                    terrain.on_plate(after.x + dx * width, after.z + dz * width)
                });
        if bases_over(terrain, after.x, after.z)
            .iter()
            .any(|b| *b > after.y + 0.5)
        {
            self.report.under_a_top += 1;
        }
        if !dead && run > 0.0 && terrain.on_plate(after.x, after.z) {
            let d = 0.01;
            let inside = terrain.on_plate(after.x + d, after.z)
                && terrain.on_plate(after.x - d, after.z)
                && terrain.on_plate(after.x, after.z + d)
                && terrain.on_plate(after.x, after.z - d);
            if !inside {
                self.report.at_edge += 1;
            }
        }
        // The breath step, which follows the movement step in a real tick,
        // against the walk's own book of the body's air. Its head is under
        // when it is alive, in the water (not in flight, not in the air) and
        // its feet are more than `HEAD_UNDER` below the floating height.
        let alive = self.conn.hp > 0.0 && !self.conn.death_processed;
        let in_water = alive && self.conn.flight.is_none() && !self.conn.vertical.airborne;
        let under = in_water && float_after.is_some_and(|float| after.y < float - HEAD_UNDER);
        let full = air_full(self.skill);
        let mut owed = 0.0;
        if under {
            self.report.under += 1;
            self.air = (self.air - dt).max(0.0);
            if self.air <= 0.0 {
                self.drown_clock += dt;
                if self.drown_clock >= 2.0 {
                    self.drown_clock -= 2.0;
                    owed = drowning_cost(self.drown_step);
                    self.drown_step += 1;
                    self.report.drowned += 1;
                }
            }
        } else {
            self.air = (self.air + dt * 10.0).min(full);
            self.drown_step = 0;
            self.drown_clock = 0.0;
        }
        let hp_at_breath = self.conn.hp;
        breathe(&mut self.conn, &self.terrain, dt);
        let air = self.conn.air.unwrap_or(f32::NAN);
        assert!(
            (air - self.air).abs() <= 1e-3,
            "tick {n}: the server has {air} s of air where the walk has {} (head under: {under}) \
             at {after:?}",
            self.air
        );
        assert!(
            self.conn.hp == (hp_at_breath - owed).max(0.0),
            "tick {n}: a breath that should cost {owed} took {hp_at_breath} to {} at {after:?}",
            self.conn.hp
        );
        // The death sweep, which follows in a real tick.
        if self.conn.hp <= 0.0 {
            self.conn.death_processed = true;
        }
        self.tick += 1;
        self.door_moved = false;
    }
}

fn play(u: &mut arbitrary::Unstructured, walk: &mut Walk) -> arbitrary::Result<()> {
    while walk.tick < MAX_WALK_TICKS && !u.is_empty() {
        // The dead mostly respawn before long, somewhere: a walk spent lying
        // dead tests one rule over and over.
        if walk.conn.death_processed && u.ratio(3u8, 4u8)? {
            let (x, z) = draw_point(u, &walk.terrain)?;
            walk.conn.hp = walk.conn.max_hp;
            walk.conn.death_processed = false;
            walk.place(x, z);
        }
        match u.int_in_range(0..=21u8)? {
            // A door is worked, by whoever.
            20 | 21 => {
                walk.work_door(u.int_in_range(0..=1u8)?.into());
                walk.tick();
            }
            // A run: the same Move for a while, as a held key sends it.
            0..=10 => {
                let direction = draw_direction(u)?;
                let facing = draw_facing(u)?;
                for _ in 0..u.int_in_range(1..=30u8)? {
                    if walk.tick >= MAX_WALK_TICKS {
                        break;
                    }
                    walk.send_move(direction, facing, true);
                    walk.tick();
                }
            }
            // Several Moves inside one tick, as a client that sends faster
            // than the world ticks: the body still moves once.
            11 => {
                for _ in 0..u.int_in_range(2..=6u8)? {
                    let direction = draw_direction(u)?;
                    let facing = draw_facing(u)?;
                    walk.send_move(direction, facing, true);
                }
                walk.tick();
            }
            // Silence, past the stale-move threshold some of the time.
            12 => {
                for _ in 0..u.int_in_range(1..=14u8)? {
                    if walk.tick >= MAX_WALK_TICKS {
                        break;
                    }
                    walk.tick();
                }
            }
            13 => {
                let line = draw_fly_line(u)?;
                walk.hear(ClientWorldMsg::GmCommand { line });
                walk.tick();
            }
            14 => {
                walk.hear(ClientWorldMsg::GmCommand {
                    line: "fly off".to_string(),
                });
                walk.tick();
            }
            15 | 16 => {
                let height = draw_fling_height(u)?;
                walk.hear(ClientWorldMsg::DevFling { height });
                walk.tick();
            }
            // A death where it stands, on the ground, in the air or in flight.
            17 => {
                walk.conn.hp = 0.0;
                walk.tick();
            }
            // The link drops, or comes back.
            18 => {
                walk.conn.linkdead_since = match walk.conn.linkdead_since {
                    Some(_) => None,
                    None => Some(walk.now()),
                };
                walk.tick();
            }
            // A Move the handler has already seen the number of.
            _ => {
                let direction = draw_direction(u)?;
                let facing = draw_facing(u)?;
                walk.send_move(direction, facing, false);
                walk.tick();
            }
        }
    }
    Ok(())
}

/// Hops about the small place `at`: a jump or none, and a direction held until
/// the body is down again or a while longer. Gone from there, it is put back.
fn hop_about(u: &mut arbitrary::Unstructured, walk: &mut Walk, at: Vec3f) -> arbitrary::Result<()> {
    for _ in 0..u.int_in_range(4..=16u8)? {
        if walk.conn.pos.distance_to(at) > 2.0 && !walk.conn.death_processed {
            walk.place_at(at);
        }
        let direction = draw_direction(u)?;
        let jumps = u.ratio(3u8, 4u8)?;
        for k in 0..u.int_in_range(2..=18u8)? {
            walk.send_move(direction, (0.0, jumps && k == 0), true);
            walk.tick();
        }
    }
    Ok(())
}

/// A walk built from `data` and played to its end (the fuzz entry). An input
/// the builder cannot finish a step from just ends there.
pub fn walk(data: &[u8]) -> WalkReport {
    let mut input = arbitrary::Unstructured::new(data);
    let Ok(terrain) = draw_ground(&mut input) else {
        return WalkReport::default();
    };
    let Ok(terrain) = with_doors(&mut input, &terrain) else {
        return WalkReport::default();
    };
    let Ok((terrain, on_it)) = with_close_quarters(&mut input, &terrain) else {
        return WalkReport::default();
    };
    let Ok(start) = draw_start(&mut input, &terrain) else {
        return WalkReport::default();
    };
    let Ok((x, z)) = draw_start_at_a_door(&mut input, &terrain, start) else {
        return WalkReport::default();
    };
    let Ok(skill) = input.choose(&[0i32, 0, 60, 200]).copied() else {
        return WalkReport::default();
    };
    // A full breath, or what a body that came back to the world in the middle
    // of a dive has left (the server keeps it for a body that leaves): a walk
    // is twelve seconds long and a breath thirty or more.
    let Ok(air) = input
        .choose(&[f32::INFINITY, f32::INFINITY, 4.0, 1.0, 0.2, 0.0])
        .copied()
    else {
        return WalkReport::default();
    };
    let air = air.min(air_full(skill));
    let mut server = renet::RenetServer::new(super::connection_config());
    server.add_connection(CLIENT);
    let started = Instant::now();
    let mut conn = PerConnection::from_spawn(spawn(), started);
    conn.ready = true;
    conn.in_world = true;
    conn.is_gm = true;
    conn.utility_skills.insert("swimming".to_string(), skill);
    conn.air = Some(air);
    let mut walk = Walk {
        server,
        conn,
        terrain,
        started,
        tick: 0,
        sequence: 0,
        fall: None,
        skill,
        air,
        drown_step: 0,
        drown_clock: 0.0,
        had_room: false,
        told: std::env::var_os("PD_SOAK_WALK_HEX").is_some(),
        door_moved: false,
        looked_from: None,
        report: WalkReport::default(),
    };
    let hopped = match on_it {
        Some(at) => {
            walk.place_at(at);
            hop_about(&mut input, &mut walk, at)
        }
        None => {
            walk.place(x, z);
            Ok(())
        }
    };
    let _ = hopped.and_then(|()| play(&mut input, &mut walk));
    walk.report
}

/// A level 20 Human Cleric beside the banker with some coin, standing in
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
        // Beside the town's banker, so every sitting is in her reach.
        pos: {
            let at = super::npcs::all()
                .iter()
                .find(|n| n.has_kind("banker"))
                .map_or(super::STARTER_SPAWN, |n| n.position());
            (at.x, at.y, at.z)
        },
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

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

    /// The wire soak: random datagrams and packets through the world's real
    /// socket and the libraries under it (fuzzing/wire.rs), from a fixed seed.
    /// Nothing let through may panic a library, and an honest player is still
    /// heard at the end of every run. The coverage-guided run is
    /// `cargo +nightly fuzz run wire`.
    #[test]
    fn random_datagrams_never_end_the_world() {
        // More runs on request, the first the same ones:
        // `PD_SOAK_WIRES=50000 cargo test random_datagrams`.
        let runs = std::env::var("PD_SOAK_WIRES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(3_000, |asked| asked.max(3_000));
        const SHARE: usize = 50;
        let _one_at_a_time = crate::world::every_core();
        let next = AtomicUsize::new(0);
        let total = Mutex::new(super::WireReport::default());
        let cores = std::thread::available_parallelism().map_or(4, |c| c.get());
        std::thread::scope(|scope| {
            for _ in 0..cores {
                scope.spawn(|| loop {
                    let share = next.fetch_add(1, Ordering::Relaxed);
                    if share * SHARE >= runs {
                        break;
                    }
                    let seed = 0x0050_445f_5749_5245 ^ ((share as u64) << 32);
                    let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
                    let mut buf: Vec<u8> = Vec::with_capacity(4096);
                    for _ in 0..SHARE {
                        buf.clear();
                        buf.resize(256 + (rng.next_u32() as usize) % 3000, 0);
                        rng.fill_bytes(&mut buf);
                        let played = std::panic::catch_unwind(|| super::wire(&buf));
                        let report = played.unwrap_or_else(|why| {
                            let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
                            eprintln!("a wire run failed on the bytes {hex}");
                            std::panic::resume_unwind(why)
                        });
                        *total.lock().expect("no run panics") += report;
                    }
                });
            }
        });
        let total = total.into_inner().expect("no run panics");
        println!("{total:?}");
        // The soak means nothing if everything was turned away at the door,
        // or nothing was.
        let enough = total.datagrams > 8_000
            && total.packets > 8_000
            && total.heard > 5_000
            && total.dropped > 2_000;
        assert!(
            enough,
            "the runs did not go where the rules bite: {total:?}"
        );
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

    /// Walks the coverage-guided fuzzer found breaking a rule, each played
    /// again in every `cargo test` once its fault was fixed.
    #[test]
    fn the_walks_the_fuzzer_found_keep_the_rules() {
        // The first: down a slope with its rim over a block it could step
        // onto, another close on its other side: where the first came to stand
        // less than a millimetre more than a step over the ground, the body was
        // let down beside it and had no room there (2026-12-23).
        // The second: a GM's flight ended inside a low block, under a lintel
        // exactly a body's height over the block's top. The server stood the
        // body on the top, the last digit of a number lower than the top (its
        // head stopped at the lintel), and the soak took it for a body left
        // under the block. The fault was the soak's (2026-12-24).
        // The third broke no rule there was: a GM's flight ended on a stair
        // in a doorway, inside a block's column, where the only place to put
        // the body lay off the plate, so it was held where it stood. The
        // server looked for a way out again on every tick it stood there,
        // 3 ms of each, and the fuzzer wrote the walk down as a slow one
        // (2026-12-24).
        // The fourth: falling past the side of a stair, hard against a block
        // on its other side. The push off the tread it grazed went a little
        // into the block, four rounds of pushing ended a third of a
        // millimetre short of free, and the body, told it had no room to go
        // on down, landed on the edge of a tread it could not rest on
        // (2026-12-24).
        // The fifth is the same on foot: off the edge of a stack of crates at
        // the plate's edge, where the push off the one top over its feet led
        // off the plate. No room on the way to the ground, so its footing was
        // a top a hand lower, under its rim; from there the tops beside it
        // pushed it clear along the edge, and the next tick let it down
        // (2026-12-24).
        // The sixth broke the soak's own rule and none of the game's: a body
        // put down inside a block (nowhere near would do for a placement) was
        // found a way out by its first step, a pace and a half off; it died,
        // was put down on the same spot, and was found the same way out
        // again, as it should be. The soak took the second search for one
        // made twice from a spot the first had left the body on (2026-12-24).
        // The seventh was the soak's too: a body buried in a stair under a low
        // deck (a GM flung where it stood in the flight's side) fell to the
        // tread under its rim that the server's rule gives it, and came to
        // rest there, free. The soak's copy of the rule asked of a body with
        // room where it is what the server asks only of one a push moves
        // (room for its head on the top it would step onto), so it held the
        // body up a tread higher, on a tread the server lets it down from
        // (2026-12-24).
        // The eighth was the soak's as well: a GM who had flown into a rock
        // was flung, in there, up to where a slab's underside stopped his
        // head, a centimetre short of the rock's top. The soak counts a top
        // within two centimetres over a body's feet as the floor it stands
        // on, so it took him for a free body standing on the rock and asked
        // of him what it asks of one: not to fall through that floor, and to
        // have room where he came to. The server could not stand him on a top
        // his head has no room on, and let him back down into the rock he was
        // in. A top is a body's floor only as far over its feet as its head
        // has room (2026-12-24; found on the vehicles branch's corpus, in the
        // open doors build as shipped).
        const FOUND: [&[u8]; 8] = [
            &[
                0xc6, 0xc6, 0x7e, 0x10, 0xf2, 0x00, 0x99, 0x21, 0x00, 0x9b, 0x89, 0x00, 0x00, 0x00,
                0x31, 0xff, 0x21, 0x9d, 0xb1, 0xb1, 0x67, 0x69, 0x76, 0x65, 0x20, 0xce, 0x45, 0x2b,
                0xc6, 0x7d, 0xfe, 0x3d, 0x36, 0xe9, 0xe9, 0xe9, 0xe9, 0xe9, 0xb1, 0xb1, 0xb1, 0xb1,
                0xe9, 0xe9, 0xe9, 0xe9, 0xe9, 0x9d, 0x9d, 0x63, 0x62, 0x62, 0x62, 0x9d, 0x9d, 0x9d,
                0x9d, 0x9d, 0x9d, 0x9d, 0x9d, 0x9d, 0xed, 0xed, 0x46, 0x23, 0xc5, 0xe3, 0x21, 0x84,
                0x23, 0xa5, 0x4d, 0x00, 0x00, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
                0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
                0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
                0x00, 0x00, 0x00, 0x5a, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0xed, 0x08, 0x08,
                0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
                0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
                0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
                0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x00, 0x00, 0x08, 0x9d, 0x9d,
                0x9d, 0x9d, 0xb1, 0xb1, 0x67, 0x69, 0x76, 0x65, 0x20, 0xce, 0x45, 0x4b,
            ],
            &[
                0x00, 0x01, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0xc5, 0x00, 0x16, 0x21, 0x84, 0x23,
                0xff, 0x00, 0x00, 0xc5, 0x00, 0x16, 0x00, 0x84, 0xff, 0xca, 0x00, 0xff, 0xff, 0xff,
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xee, 0x00, 0x00, 0x1b, 0xff, 0xff, 0x1a, 0xff,
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfd, 0x00, 0xd4, 0x00, 0x42, 0x23, 0xc5,
                0xe3, 0x21, 0x84, 0x32, 0x23, 0xff, 0x06, 0x00, 0xc5, 0x00, 0x16, 0x00, 0x86, 0xff,
                0x00, 0x00, 0x00, 0x00, 0x46, 0x23, 0xc5, 0xe3, 0x21, 0x55, 0x27, 0x00, 0x00, 0x41,
                0x00, 0x04, 0x00, 0xff, 0xff, 0xff, 0x1a, 0xff, 0xff, 0xff, 0x1e, 0xff, 0xff, 0xff,
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x86, 0xff, 0x00, 0x23, 0x00, 0xc5, 0x46, 0x00,
                0xe3, 0x00, 0x21, 0x55, 0x27, 0x01, 0x00, 0x41, 0x00, 0x04, 0x00, 0xff, 0xff, 0xff,
                0x1a, 0xff, 0xff, 0xff, 0x1e, 0xff, 0xff, 0x24, 0xff, 0xff, 0xff, 0x00, 0xff, 0x01,
                0x00, 0x00, 0x1b, 0xff, 0xff, 0x1a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x66, 0x6c, 0x79, 0x20, 0x20, 0xff, 0xff,
                0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0x21, 0x55, 0x0a, 0x00, 0x20, 0xfe,
            ],
            &[
                0x00, 0x2b, 0x4a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02, 0xff, 0xff, 0x19, 0x19,
                0x19, 0x19, 0xfb, 0xfb, 0xfb, 0xfb, 0x04, 0x00, 0x30, 0x24, 0xff, 0x01, 0x00, 0x4d,
                0x4d, 0x4d, 0x4d, 0x4d, 0x4d, 0x4d, 0x4d, 0x00, 0x66, 0xf6, 0x7b, 0x00, 0x04, 0x01,
                0x08, 0x2a, 0x0b, 0x66, 0x6c, 0x79, 0x20, 0x30, 0x55, 0x0a, 0xff, 0xbf, 0xff, 0x00,
                0x00, 0x60, 0xad, 0x00, 0xff, 0x4a, 0x08, 0x2a, 0x0b, 0xff, 0xcf, 0x68, 0xaa, 0xae,
                0xbf, 0x55, 0xff, 0xff, 0xff, 0x68, 0x99, 0x99, 0x99, 0x99, 0x99, 0xb1, 0xb1, 0xb1,
                0xb1, 0xb1, 0xb1, 0xb1, 0xb1, 0xb1, 0xb1, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x02, 0xb1, 0xb1, 0xb1, 0xb1, 0xb1, 0xb1, 0xb1, 0xb1, 0x31, 0xb1, 0xb1, 0xb1, 0xb1,
                0xb1, 0xb1, 0xb1, 0xb1, 0xe4, 0xbf, 0xff, 0x00, 0xb0, 0xb0, 0xb0, 0x30, 0x23, 0x19,
                0x92, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0x32, 0xff, 0x21, 0x95, 0x23, 0x7a,
                0x05, 0x9a, 0x18, 0x99, 0x99, 0x89, 0xad, 0x00, 0xff, 0x95, 0x9a, 0x23, 0x7a, 0x05,
                0x9a, 0x18, 0x99, 0x99, 0x09, 0x00, 0xff, 0xb9, 0xfc, 0xca, 0x07, 0x6f, 0x32, 0x32,
                0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0xca, 0x00, 0x27, 0x09, 0xbf,
                0xee, 0x14, 0xf7, 0xe2, 0x7f, 0x00, 0x02, 0x01, 0x00, 0x00, 0x06, 0xff, 0xfd, 0xfd,
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x05, 0x85, 0x85,
                0x00, 0x74, 0x74, 0xff, 0xff, 0xff, 0x52, 0x3a, 0x68, 0x68, 0x68, 0x2a, 0x68, 0xc6,
                0xc6,
            ],
            &[
                0x00, 0x01, 0xff, 0xff, 0xff, 0xff, 0x00, 0x80, 0xee, 0x00, 0x00, 0x1b, 0xff, 0xff,
                0x1a, 0xff, 0xff, 0xff, 0x00, 0xff, 0xff, 0xff, 0xd4, 0xff, 0x3f, 0x31, 0xb2, 0xb1,
                0xe9, 0xe9, 0xff, 0x00, 0x42, 0x23, 0x6c, 0x6c, 0x30, 0x00, 0x00, 0x00, 0x97, 0x49,
                0xc8, 0x49, 0x3a, 0x49, 0x49, 0x5d, 0xb1, 0x49, 0x49, 0x49, 0xec, 0x49, 0xfc, 0x49,
                0x00, 0x00, 0x00, 0x80, 0x49, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa,
                0xc5, 0xc4, 0xc5, 0xc5, 0x00, 0x00, 0x00, 0x80, 0x49, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa,
                0xaa, 0xaa, 0xaa, 0xaa, 0xc5, 0xc4, 0xc5, 0xc5, 0xc5, 0xc5, 0xc5, 0xc5, 0xc5, 0xc5,
                0xc5, 0xc5, 0xc5, 0xc5, 0xc5, 0xc5, 0xc5, 0xff, 0xff, 0xff, 0xff, 0xc5, 0xc5, 0xc5,
                0xc5, 0xc5, 0xfd, 0xfd, 0xfd, 0xfd, 0xfd, 0xfd, 0xfd, 0xfd, 0xfd, 0xfd, 0xfd, 0xff,
                0x5d, 0x01, 0xd0, 0x03, 0x00, 0xff, 0x6c, 0xff, 0xff, 0x7a, 0x6c, 0x6c,
            ],
            &[
                0x00, 0x25, 0xd5, 0x26, 0x8a, 0x00, 0x00, 0x00, 0xd7, 0x00, 0xa5, 0xd5, 0x26, 0x8a,
                0x00, 0x7e, 0x00, 0x00, 0xd7, 0x00, 0x2b, 0x7f, 0x00, 0x3a, 0xff, 0xff, 0xff, 0xff,
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
                0x04, 0x67, 0x65, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x93, 0xfb, 0x00,
                0x67, 0xf7, 0xf7, 0xf7, 0xf7, 0xf7, 0xf7, 0xfb, 0x01, 0x88, 0x00, 0x2b, 0x36, 0xed,
                0x13, 0x10, 0xec, 0x5b, 0x12, 0x12, 0x12, 0xf7, 0x93, 0x93, 0x93, 0x93, 0x93, 0x93,
                0x93, 0x93, 0x93, 0x93, 0x93, 0x93, 0x93, 0x93, 0x93, 0xff, 0xff, 0x93, 0x93, 0xff,
                0x76, 0x69, 0xff, 0x12, 0x21, 0x00, 0x0c, 0x27, 0x21, 0x64, 0xb5, 0xe0, 0x9b, 0x6c,
                0xff, 0x0c, 0x0c, 0x8c, 0x0c, 0x0c, 0x0c, 0xdf, 0xff, 0x4a, 0xfb, 0x04, 0xff, 0x98,
                0x00, 0x65, 0xca, 0xca, 0xc0, 0xc0, 0x01, 0x00, 0x00, 0x00, 0x00, 0x5b, 0x00, 0xca,
                0x6f, 0x07, 0x66, 0x65, 0xc2, 0xf5, 0xc2, 0xc2, 0xc2,
            ],
            &[
                0x00, 0x01, 0xff, 0xff, 0xff, 0xff, 0x00, 0x80, 0xc5, 0x00, 0x16, 0x99, 0x76, 0x65,
                0x93, 0x20, 0x00, 0x16, 0x00, 0x28, 0x20, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
                0x00, 0x1b, 0xff, 0xff, 0x1a, 0xff, 0xff, 0xff, 0xa5, 0xff, 0xff, 0xff, 0xd4, 0x31,
                0xff, 0xe9, 0xb1, 0x3f, 0xb2, 0xe9, 0xff, 0x00, 0x42, 0x23, 0x6c, 0x6c, 0x6c, 0x7a,
                0x6c, 0x6c, 0x6c, 0x74, 0x7a, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x28, 0x20, 0xff, 0xff,
                0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x1b, 0xff, 0xff, 0x1a, 0xff, 0xff, 0xff, 0xa5,
                0xff, 0xff, 0xff, 0xd4, 0x31, 0xff, 0xe9, 0xb1, 0x3f, 0xb2, 0xe9, 0xff, 0x00, 0x42,
                0x23, 0x6c, 0x6c, 0x6c, 0x7a, 0x6c, 0x6c, 0x6c, 0x74, 0x7a, 0x00, 0x00, 0x00, 0x2c,
                0x00, 0x41, 0x01, 0x05, 0xe8, 0x00, 0x3f, 0xff, 0xed, 0xff, 0x00, 0x00, 0x00, 0x00,
                0xab, 0x09, 0x67, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfb, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x38, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21,
                0x21, 0x00, 0x00, 0x10, 0x2c, 0x21, 0x21,
            ],
            &[
                0x00, 0x00, 0x00, 0xb7, 0x00, 0xff, 0xff, 0xff, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x0a,
                0x67, 0xff, 0x65, 0x68, 0xff, 0x0d, 0xa8, 0x98, 0x21, 0x15, 0x0c, 0x21, 0x00, 0x22,
                0x35, 0x0c, 0x21, 0x00, 0x01, 0x00, 0x2b, 0x41, 0x2b, 0x10, 0x2b, 0x41, 0x2b, 0x10,
                0xff, 0xff, 0xdf, 0xff, 0xff, 0xff, 0x8b, 0x25, 0x8b, 0xff, 0xff, 0xff, 0xff, 0xff,
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x41, 0x2a, 0x2b, 0x10, 0x00,
                0x8b, 0x00, 0x8b, 0x00, 0x8b, 0x00, 0x8b, 0x00, 0x8b, 0x00, 0xff, 0xff, 0xff, 0xff,
                0xdf, 0xff, 0xff, 0xff, 0xff, 0x20, 0xff, 0x67, 0x65, 0x8b, 0x25, 0x8b, 0x41, 0x2b,
                0x10, 0xf1, 0xff, 0xff, 0x8b, 0x00, 0x8b, 0x00, 0x8b, 0x00, 0xff, 0xff, 0xff, 0xff,
                0xdf, 0xff, 0xff, 0xff, 0xff, 0x20, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x2c,
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x60, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
                0xff, 0xff, 0x0f, 0x00, 0x00, 0x67, 0x65, 0x8b, 0x25, 0x8b, 0x00, 0x00, 0x0a, 0x67,
                0xff, 0x65, 0x41, 0x2b, 0x10, 0xf1, 0xff, 0x68, 0xff, 0x0d, 0xa8, 0x98, 0x21,
            ],
            &[
                0x0a, 0x67, 0xff, 0x65, 0x69, 0x01, 0xf2, 0x57, 0x67, 0xde, 0x78, 0xf3, 0x8c, 0x71,
                0xff, 0xff, 0x59, 0x71, 0x71, 0x9d, 0x71, 0x71, 0x71, 0xd6, 0x8d, 0x71, 0x71, 0xef,
                0xff, 0x71, 0x70, 0x9d, 0x71, 0x71, 0x71, 0xd6, 0x97, 0x71, 0x71, 0xf4, 0xbf, 0xff,
                0x00, 0x00, 0x60, 0xad, 0x00, 0xff, 0x35, 0x2e, 0x65, 0x08, 0xff, 0xff, 0xff, 0xff,
                0xff, 0xff, 0xff, 0xff, 0x4e, 0x4e, 0x4e, 0x4e, 0x4e, 0x4e, 0x4e, 0x4e, 0x4e, 0x4e,
                0x01, 0x00, 0x01, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x4e, 0x44, 0x4e, 0x4e,
                0x4e, 0x4e, 0x4e, 0x4e, 0x4e, 0x71, 0x71, 0xd6, 0x03, 0x3a, 0x00, 0x00, 0x00, 0x08,
                0x71, 0x71, 0xa8, 0x71, 0x71, 0xd6, 0x84, 0x97, 0x71, 0x71, 0xa8, 0x71, 0x71, 0xd6,
                0x84, 0x97, 0x6a, 0x71, 0x0d, 0x5c, 0xd6, 0x84, 0x97, 0x2e, 0xff,
            ],
        ];
        for bytes in FOUND {
            super::walk(bytes);
        }
    }

    /// The walk soak: four thousand random walks through the real movement
    /// step and the breath step after it (Moves of any direction through the
    /// handler, silences, flight, flings, deaths, dropped links, on small
    /// random grounds with solids on them and at their edges, half of them
    /// partly under water), from a fixed seed. Every tick is held to the
    /// rules in `Walk::tick`: on the plate, on or above the ground, out of
    /// every solid, no faster than a run, up no face and down none unhurt, a
    /// fall costing what its height costs unless deep water takes it; in the
    /// water between the bed and the floating height and no faster than a
    /// swimmer; its air used only with its head under and the drowning what
    /// the design says. The coverage-guided run is
    /// `cargo +nightly fuzz run walk`.
    #[test]
    fn random_walks_never_break_the_rules_of_where_a_body_may_be() {
        // More walks on request, the first four thousand the same ones:
        // `PD_SOAK_WALKS=150000 cargo test random_walks`.
        let walks = std::env::var("PD_SOAK_WALKS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(4_000, |asked| asked.max(4_000));
        // One walk again, as a failure below named it.
        if let Ok(asked) = std::env::var("PD_SOAK_WALK_HEX") {
            let byte = |at: usize| u8::from_str_radix(asked.get(at..at + 2)?, 16).ok();
            let bytes: Vec<u8> = (0..asked.len()).step_by(2).map_while(byte).collect();
            super::walk(&bytes);
            return;
        }
        // A share of them at a time, each share from a seed of its own, over
        // the machine's cores (one such test at a time).
        const SHARE: usize = 100;
        let _one_at_a_time = crate::world::every_core();
        let next = AtomicUsize::new(0);
        let total = Mutex::new(super::WalkReport::default());
        let cores = std::thread::available_parallelism().map_or(4, |c| c.get());
        std::thread::scope(|scope| {
            for _ in 0..cores {
                scope.spawn(|| loop {
                    let share = next.fetch_add(1, Ordering::Relaxed);
                    if share * SHARE >= walks {
                        break;
                    }
                    let seed = 0x0050_445f_5741_4c4b ^ ((share as u64) << 32);
                    let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
                    let mut buf: Vec<u8> = Vec::with_capacity(1024);
                    for _ in 0..SHARE {
                        buf.clear();
                        buf.resize(96 + (rng.next_u32() as usize) % 600, 0);
                        rng.fill_bytes(&mut buf);
                        let played = std::panic::catch_unwind(|| super::walk(&buf));
                        let report = played.unwrap_or_else(|why| {
                            let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
                            eprintln!("a walk failed; PD_SOAK_WALK_HEX={hex}");
                            std::panic::resume_unwind(why)
                        });
                        *total.lock().expect("no walk panics") += report;
                    }
                });
            }
        });
        let total = total.into_inner().expect("no walk panics");
        println!("{total:?}");
        // The soak means nothing if the bodies stood still on flat ground:
        // it has to have walked, been refused, been held at an edge, been
        // turned by a solid, fallen, landed hard, flown and died, many times;
        // and swum, dived, waded in, climbed out, been caught by deep water
        // and drowned; and jumped, stood on decks and gone under them; and gone
        // through doors, and been waited for by them.
        let enough = total.ticks > 500_000
            && total.steps > 120_000
            && total.refused > 10_000
            && total.at_edge > 50_000
            && total.beside_solid > 6_000
            && total.airborne > 100_000
            && total.hard_landings > 1_200
            && total.flown > 40_000
            && total.dead > 5_000
            && total.swum > 150_000
            && total.under > 100_000
            && total.carried > 20_000
            && total.waded_in - total.over_an_open_edge > 80
            && total.climbed_out > 120
            && total.caught > 1_000
            && total.drowned > 400
            && total.jumped > 2_000
            && total.on_top > 4_000
            && total.under_a_top > 2_000
            && total.doors_worked > 1_500
            && total.doors_waited > 10
            && total.in_a_doorway > 1_200
            && total.held_by_its_rim > 1_000
            && total.squeezed > 150;
        assert!(
            enough,
            "the walks did not go where the rules bite: {total:?}"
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
