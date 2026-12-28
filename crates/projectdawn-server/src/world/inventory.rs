//! Track 13.1 — server-side player inventory.
//!
//! The in-memory shape of what each player owns. For Track 13.1 only
//! the base 8-slot row matters; bags-as-items and the paperdoll come
//! in 13.2 / 13.3.
//!
//! Today the client is still authoritative for slot-to-slot moves;
//! the server's view is informational — populated by loot grants
//! server-side, persisted on disconnect, but not yet driving the
//! wire snapshot the client renders from. 13.2 takes that step;
//! this module is the shape it converges to.

use crate::db::{BankItemRow, InventoryRow};
use crate::world::items;
use std::collections::HashMap;

/// Track 14.3 — parse a `bag_<i>` location string to its base-slot
/// index. Returns `None` for non-bag locations (`"base"`, `"equip"`)
/// or malformed / out-of-range bag indices.
fn parse_bag_location(loc: &str) -> Option<u8> {
    let suffix = loc.strip_prefix("bag_")?;
    let idx: u32 = suffix.parse().ok()?;
    // Real bags key by their base slot; `bag_255` is the held bag's
    // contents (CURSOR_BAG_KEY) — parseable so persistence and peeks
    // reach it, while every mutating entry point rejects it via
    // `reject_held_bag_slot`.
    if idx >= BASE_SLOT_COUNT as u32 && idx != CURSOR_BAG_KEY as u32 {
        return None;
    }
    Some(idx as u8)
}

/// Track 14.3 — bag inner slots cannot hold a bag-typed item.
/// Mirrors the GDScript "no bag-in-bag" rule (`Inventory.add_item`
/// only places bags in base slots).
fn is_bag_item(path: &str) -> bool {
    items::bag_num_slots(path).is_some()
}

/// Full-bags-move (scope settled 2026-09-17): the contents of a bag riding
/// the CURSOR live in the same `bags` map under this sentinel key, so
/// persistence (`bag_255` rows), weight, the death strip (`all_stacks` /
/// `clear_all` iterate the map) and snapshots all cover them for free.
/// The key can never collide with a real base slot (BASE_SLOT_COUNT is 8).
pub const CURSOR_BAG_KEY: u8 = 255;

/// Why an inventory operation was refused. The text is for the log; the tick
/// turns a refusal a player can reach into its own chat line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MoveError {
    #[error("that bag is in your hand")]
    BagInHand,
    #[error("cannot place a bag inside a bag")]
    BagInsideBag,
    #[error("cannot swap a bag into another bag's inner slot")]
    BagIntoBagSlot,
    #[error("bag must be emptied first")]
    BagNotEmpty,
    #[error("bag must be emptied before destroying")]
    BagNotEmptyToDestroy,
    #[error("bag slot out of range")]
    BagSlotOutOfRange,
    #[error("your bags are full")]
    BagsFull,
    #[error("base item not equippable in this slot")]
    BaseItemNotEquippableHere,
    #[error("base slot out of range")]
    BaseSlotOutOfRange,
    #[error("cursor occupied")]
    CursorOccupied,
    #[error("destination bag slot out of range")]
    DestinationBagSlotOutOfRange,
    #[error("dst holds a different item")]
    DifferentItem,
    #[error("empty item_path")]
    EmptyItemPath,
    #[error("equip slot empty")]
    EquipSlotEmpty,
    #[error("equip slot out of range")]
    EquipSlotOutOfRange,
    #[error("inventory full")]
    InventoryFull,
    #[error("bag does not exist at base index")]
    NoBagAtSlot,
    #[error("no bag rests in that vault slot")]
    NoBankedBag,
    #[error("destination bag does not exist")]
    NoDestinationBag,
    #[error("a NO DROP item cannot go there")]
    NoDrop,
    #[error("source bag does not exist")]
    NoSourceBag,
    #[error("item not equippable in this slot")]
    NotEquippableHere,
    #[error("src == dst")]
    SameSlot,
    #[error("slot out of range")]
    SlotOutOfRange,
    #[error("source bag slot out of range")]
    SourceBagSlotOutOfRange,
    #[error("source slot empty")]
    SourceEmpty,
    #[error("destination stack would exceed the item's stack size")]
    StackSizeExceeded,
    #[error("source has fewer items than split count")]
    TooFewToSplit,
    #[error("unsupported location")]
    UnsupportedLocation,
    #[error("vault slot out of range")]
    VaultSlotOutOfRange,
    #[error("zero count")]
    ZeroCount,
}

/// The held bag's contents are not addressable from the wire — no window
/// is open on a bag riding the cursor, so any intent naming `bag_255` is
/// forged or stale. Applied by every mutating entry point; `peek_at`
/// stays permissive so the delta fan can still read re-keyed inners.
fn reject_held_bag_slot(parsed: &SlotRefInt) -> Result<(), MoveError> {
    if let SlotRefInt::Bag(b, _) = parsed {
        if *b == CURSOR_BAG_KEY {
            return Err(MoveError::BagInHand);
        }
    }
    Ok(())
}

/// Track 14.3 — typed view of a wire `(location, slot)` pair.
/// The cursor slot (PD_W0027) is a location with no slot index —
/// the wire still carries a slot number for it, which is ignored.
enum SlotRefInt {
    Base(usize),
    Bag(u8, usize),
    Cursor,
}

fn parse_slot_ref(loc: &str, slot: u32) -> Result<SlotRefInt, MoveError> {
    if loc == "base" {
        let idx = slot as usize;
        if idx >= BASE_SLOT_COUNT {
            return Err(MoveError::BaseSlotOutOfRange);
        }
        return Ok(SlotRefInt::Base(idx));
    }
    if loc == "cursor" {
        return Ok(SlotRefInt::Cursor);
    }
    if let Some(base_idx) = parse_bag_location(loc) {
        return Ok(SlotRefInt::Bag(base_idx, slot as usize));
    }
    Err(MoveError::UnsupportedLocation)
}

/// Track 14.2 — running totals of stat bonuses contributed by the
/// currently-equipped item set. Cached on `PerConnection` so the
/// recompute pass knows what to subtract before re-summing across
/// the new equipment map. Kept distinct from buff deltas so spells
/// like Bless can co-exist with equipment changes without either
/// stomping the other.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EquipStatBonuses {
    pub strength: i32,
    pub dexterity: i32,
    pub agility: i32,
    pub intelligence: i32,
    pub wisdom: i32,
    pub charisma: i32,
    pub constitution: i32,
    pub max_hp: f32,
    pub max_mp: f32,
    pub max_stamina: f32,
    pub armor: i32,
}

/// Track 14.2 — outcome flags from `recompute_equipped_stats`. The
/// caller fans `HealthUpdate` / `ManaUpdate` / `StaminaUpdate` when
/// the corresponding max moved so peers' target frames refresh.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RecomputeResult {
    pub max_hp_changed: bool,
    pub max_mp_changed: bool,
    pub max_stamina_changed: bool,
}

impl RecomputeResult {
    pub fn any_resource_max_changed(&self) -> bool {
        self.max_hp_changed || self.max_mp_changed || self.max_stamina_changed
    }
}

/// Track 14.2 — rebuild the effective stats / max resources / armor
/// from the connection's equipment map. Diffs the new gear total
/// against `conn.equip_stat_bonuses` and applies the signed delta
/// directly to `conn.{strength, ..., max_hp, max_mp, max_stamina,
/// equipped_armor}`. Current hp / mp / stamina are clamped against
/// the new max when the max moves down (mirrors GDScript
/// `set_hp(hp)` after `remove_item_bonuses`); current resources are
/// NOT bumped when the max moves up — the player has to heal back
/// into the new headroom, matching `apply_item_bonuses` which only
/// touches `max_*` not the current value.
///
/// Items not in the registry contribute nothing — they're already
/// rejected by `equip_from_base` (Track 14.1), so any orphaned
/// path that slipped in via persistence simply leaves the bonuses
/// at their prior state. Floors: max_hp >= 1, max_mp >= 0, max_stamina >= 1.
pub fn recompute_equipped_stats(
    conn: &mut crate::world::connection::PerConnection,
) -> RecomputeResult {
    let prev = conn.equip_stat_bonuses;
    let mut next = EquipStatBonuses::default();
    for entry in conn.inventory.equipment.values() {
        let Some(item) = items::lookup(&entry.item_path) else {
            continue;
        };
        next.strength += item.str_bonus;
        next.dexterity += item.dex_bonus;
        next.agility += item.agi_bonus;
        next.intelligence += item.int_bonus;
        next.wisdom += item.wis_bonus;
        next.charisma += item.cha_bonus;
        next.constitution += item.con_bonus;
        next.max_hp += item.max_hp_bonus;
        next.max_mp += item.max_mp_bonus;
        next.max_stamina += item.max_stamina_bonus;
        next.armor += item.armor;
    }
    // Stats — straight signed-delta apply.
    conn.strength += next.strength - prev.strength;
    conn.dexterity += next.dexterity - prev.dexterity;
    conn.agility += next.agility - prev.agility;
    conn.intelligence += next.intelligence - prev.intelligence;
    conn.wisdom += next.wisdom - prev.wisdom;
    conn.charisma += next.charisma - prev.charisma;
    conn.constitution += next.constitution - prev.constitution;

    // Resource maxes — signed delta + floor. Current is clamped down
    // if max dropped below it.
    let prev_max_hp = conn.max_hp;
    let prev_max_mp = conn.max_mp;
    let prev_max_stamina = conn.max_stamina;
    conn.max_hp = (conn.max_hp + (next.max_hp - prev.max_hp)).max(1.0);
    conn.max_mp = (conn.max_mp + (next.max_mp - prev.max_mp)).max(0.0);
    conn.max_stamina = (conn.max_stamina + (next.max_stamina - prev.max_stamina)).max(1.0);
    if conn.hp > conn.max_hp {
        conn.hp = conn.max_hp;
    }
    if conn.mp > conn.max_mp {
        conn.mp = conn.max_mp;
    }
    if conn.stamina > conn.max_stamina {
        conn.stamina = conn.max_stamina;
    }

    conn.equipped_armor = next.armor.max(0);
    conn.equip_stat_bonuses = next;

    RecomputeResult {
        max_hp_changed: conn.max_hp != prev_max_hp,
        max_mp_changed: conn.max_mp != prev_max_mp,
        max_stamina_changed: conn.max_stamina != prev_max_stamina,
    }
}

/// Mirror of the client's `Inventory.BASE_SLOT_COUNT` constant. The
/// 8 flat slots a player has before bags. The full inventory model
/// adds per-bag rows (Track 13.2) and equipment (Track 13.3); the
/// server tracks all three under different `location` strings.
pub const BASE_SLOT_COUNT: usize = 8;

/// Track 13.3 — paperdoll slot count. Matches the client's
/// `Equipment.SLOTS` array length (weapon, offhand, head, chest,
/// legs, feet, hands, ring, neck, ammo) and the
/// `protocol::world::EquipSlot` enum order.
pub const EQUIP_SLOT_COUNT: u8 = 10;

/// The ammo slot (user, 2026-11-13; EQ's shape): `EquipSlot::Ammo`, the last
/// paperdoll slot. Only an ammo-typed item goes in it
/// (`items::is_equippable_in_slot`), and every bow shot takes one from it
/// (`take_one_from_equip`); with none, no shot.
pub const AMMO_SLOT: u8 = 9;

/// Banker slice 2 — fixed item-vault sizes. The per-character bank holds 10
/// slots; the 2-slot vault is shared across all of an account's characters
/// (EQ shared bank).
pub const BANK_VAULT_SLOTS: usize = 10;
pub const ACCOUNT_VAULT_SLOTS: usize = 2;

#[derive(Debug, Clone, PartialEq)]
pub struct InventoryEntry {
    pub item_path: String,
    pub count: u32,
}

/// Merge a moved stack into a same-item destination, respecting the item's
/// `stack_size`. Returns the new destination entry plus whatever did not fit,
/// which the caller must put back at the source slot.
///
/// The move paths used to merge with a bare `saturating_add`, so dragging one
/// stack onto another could build a stack larger than the item allows — a
/// 41-stack of bread whose limit was 10 turned up in a 2026-08-20 playtest log.
/// It is not a duplication (the total is conserved), but it quietly sidesteps
/// the carry-weight pressure that four-tier coin and `Encumbrance` exist to
/// create, and it means the client and server disagreed about what a legal
/// stack even is: the client's own consolidation has always capped correctly.
///
/// Overflow stays put rather than being rejected or destroyed. Refusing the
/// whole move would be surprising when the destination has *some* room, and
/// `items::max_stack` returns `u32::MAX` for paths absent from the registry, so
/// runtime-built items keep their old unlimited behaviour.
fn merge_capped(
    existing: InventoryEntry,
    incoming: InventoryEntry,
) -> (InventoryEntry, Option<InventoryEntry>) {
    let cap = items::max_stack(&existing.item_path);
    let space = cap.saturating_sub(existing.count);
    let moved = incoming.count.min(space);
    let leftover = incoming.count - moved;
    let merged = InventoryEntry {
        item_path: existing.item_path,
        count: existing.count.saturating_add(moved),
    };
    let back = (leftover > 0).then_some(InventoryEntry {
        item_path: incoming.item_path,
        count: leftover,
    });
    (merged, back)
}

/// Which item vault a store is. The account-shared vault is how items pass
/// between an account's characters, so it takes no NO DROP item, loose or
/// inside a bag; the vault enforces that itself on every way in (`deposit`,
/// `cursor_move`), so no caller can forget it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultKind {
    Personal,
    Shared,
}

impl VaultKind {
    pub const fn from_shared(shared: bool) -> Self {
        if shared {
            VaultKind::Shared
        } else {
            VaultKind::Personal
        }
    }

    pub const fn slots(self) -> usize {
        match self {
            VaultKind::Personal => BANK_VAULT_SLOTS,
            VaultKind::Shared => ACCOUNT_VAULT_SLOTS,
        }
    }

    /// The `detail` of this vault's ledger rows.
    pub const fn ledger_detail(self) -> &'static str {
        match self {
            VaultKind::Personal => "vault",
            VaultKind::Shared => "account vault",
        }
    }
}

/// One cell of an item vault: one of the vault's own slots, or an inner slot
/// of the bag resting in one (`Inner(vault slot, inner slot)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultCell {
    Slot(usize),
    Inner(usize, usize),
}

impl VaultCell {
    /// From the wire's `(vault_slot, inner_slot)` pair.
    pub fn from_wire(vault_slot: u32, inner_slot: Option<u32>) -> Self {
        match inner_slot {
            Some(i) => VaultCell::Inner(vault_slot as usize, i as usize),
            None => VaultCell::Slot(vault_slot as usize),
        }
    }
}

/// A vault's contents in wire shape: `entries` is `(slot, item_path, count)`
/// for the vault's own filled slots, `bag_entries` is `(vault slot, inner
/// slot, item_path, count)` for what the bags resting in it hold.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VaultSnapshot {
    pub entries: Vec<(u32, String, u32)>,
    pub bag_entries: Vec<(u32, u32, String, u32)>,
}

/// What one `ItemVault::cursor_move` did, for the caller's deltas and ledger
/// rows. A move that changed nothing (a merge with no room) has both lists
/// empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VaultMove {
    /// Stacks that went INTO the vault: a bag first, then what it holds.
    pub banked: Vec<(String, u32)>,
    /// Stacks that came OUT of the vault into the hand, same order.
    pub taken: Vec<(String, u32)>,
    /// Inventory coordinates to re-send, the host first: `("cursor", 0)`,
    /// then the held bag's inner slots (`bag_255`), before and after.
    pub touched: Vec<(String, u32)>,
}

impl VaultMove {
    pub fn moved(&self) -> bool {
        !self.banked.is_empty() || !self.taken.is_empty()
    }
}

/// A stack and, when it is a bag, the stacks inside it: what crosses when the
/// stack does.
fn stack_with_contents(
    entry: &InventoryEntry,
    contents: Option<&Vec<Option<InventoryEntry>>>,
) -> Vec<(String, u32)> {
    let mut out = vec![(entry.item_path.clone(), entry.count)];
    for inner in contents.into_iter().flatten().flatten() {
        out.push((inner.item_path.clone(), inner.count));
    }
    out
}

/// Banker slice 2 — a fixed-size item store with no equipment: the 10-slot
/// per-character bank and the 2-slot account-shared bank (they differ in
/// size, persistence key and the NO DROP rule, `VaultKind`).
///
/// Since PD_W0032 a vault follows the cursor grammar and holds bags WITH
/// their contents (user, 2026-11-09: a banked bag's slots are the vault's
/// extra room, EQ's model). A bag's contents live in `bags`, keyed by the
/// vault slot the bag rests in, exactly as `PlayerInventory::bags` keys a
/// carried bag's by its base slot and the held bag's by `CURSOR_BAG_KEY`:
/// they follow their bag on every move and never exist without it. Nothing
/// in a vault is weighed (`encumbrance.rs` reads the inventory alone) and
/// nothing in it is stripped at death.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemVault {
    pub kind: VaultKind,
    pub slots: Vec<Option<InventoryEntry>>,
    /// Contents of each bag resting in a vault slot, keyed by that slot. A
    /// key exists exactly when its slot holds a bag (`sync_bag`), and its
    /// Vec is as long as the bag has slots.
    pub bags: HashMap<u8, Vec<Option<InventoryEntry>>>,
}

impl ItemVault {
    pub fn new(kind: VaultKind) -> Self {
        Self {
            kind,
            slots: vec![None; kind.slots()],
            bags: HashMap::new(),
        }
    }

    /// Would this vault refuse `item_path` on the NO DROP rule?
    pub fn refuses(&self, item_path: &str) -> bool {
        self.kind == VaultKind::Shared && items::is_no_drop(item_path)
    }

    /// Keep `bags[slot]` in step with what `slots[slot]` holds: an empty
    /// contents Vec for a bag that has none yet, no entry for anything else.
    /// The vault's `ensure_bag_init`. Contents travel with their bag, so this
    /// only ever drops an entry whose bag has already taken its Vec along.
    fn sync_bag(&mut self, slot: usize) {
        let key = slot as u8;
        let slots_in_bag = self
            .slots
            .get(slot)
            .and_then(|s| s.as_ref())
            .and_then(|e| items::bag_num_slots(&e.item_path));
        match slots_in_bag {
            Some(n) => {
                self.bags
                    .entry(key)
                    .or_insert_with(|| vec![None; n as usize]);
            }
            None => {
                self.bags.remove(&key);
            }
        }
    }

    /// The vault slots holding a bag, in slot order (HashMap order is
    /// random, and placement and rows must be deterministic).
    fn bag_keys(&self) -> Vec<u8> {
        let mut keys: Vec<u8> = self.bags.keys().copied().collect();
        keys.sort_unstable();
        keys
    }

    /// NO RENT: empty every cell holding a NO RENT item, inside banked bags
    /// too. Returns the stacks that went, (item path, count), for the ledger.
    pub fn purge_no_rent(&mut self) -> Vec<(String, u32)> {
        let doomed = |e: &InventoryEntry| items::is_no_rent(&e.item_path);
        let mut gone = Vec::new();
        let inner_cells = self.bags.values_mut().flat_map(|arr| arr.iter_mut());
        for cell in self.slots.iter_mut().chain(inner_cells) {
            if cell.as_ref().is_some_and(doomed) {
                if let Some(e) = cell.take() {
                    gone.push((e.item_path, e.count));
                }
            }
        }
        gone
    }

    /// Hydrate from DB rows, the vault's own slots first so each bag's
    /// contents Vec exists (sized from the registry) before its inner rows
    /// land. A row out of range, empty, pointing at a slot that holds no bag,
    /// or putting a bag inside a bag is dropped (same tolerance as
    /// `PlayerInventory::from_rows`).
    pub fn from_rows(kind: VaultKind, rows: &[BankItemRow]) -> Self {
        let mut v = Self::new(kind);
        let usable = |row: &&BankItemRow| row.count > 0 && !row.item_path.is_empty();
        // A dropped row is an item that is gone at the next save, so each one
        // is said where an operator will read it. None is written by this
        // server; one appears when the registry changes under a stored vault
        // (a bag renamed, or given fewer slots).
        let dropped = |row: &BankItemRow, why: &str| {
            tracing::warn!(
                vault = kind.ledger_detail(),
                bag_slot = row.bag_slot,
                slot = row.slot,
                item_path = %row.item_path,
                count = row.count,
                why,
                "vault row dropped at load"
            );
        };
        for row in rows.iter().filter(usable).filter(|r| r.bag_slot < 0) {
            let s = row.slot as usize;
            if row.slot >= 0 && s < v.slots.len() {
                v.slots[s] = Some(InventoryEntry {
                    item_path: row.item_path.clone(),
                    count: row.count as u32,
                });
                v.sync_bag(s);
            } else {
                dropped(row, "past the vault's slots");
            }
        }
        for row in rows.iter().filter(usable).filter(|r| r.bag_slot >= 0) {
            if is_bag_item(&row.item_path) {
                dropped(row, "a bag inside a bag");
                continue;
            }
            let Some(arr) = u8::try_from(row.bag_slot)
                .ok()
                .and_then(|k| v.bags.get_mut(&k))
            else {
                dropped(row, "no bag rests in that vault slot");
                continue;
            };
            let s = row.slot as usize;
            if row.slot >= 0 && s < arr.len() {
                arr[s] = Some(InventoryEntry {
                    item_path: row.item_path.clone(),
                    count: row.count as u32,
                });
            } else {
                dropped(row, "past the bag's slots");
            }
        }
        v
    }

    /// Project filled cells to DB rows: the vault's own slots (`bag_slot`
    /// -1), then each banked bag's contents under its vault slot.
    pub fn to_rows(&self) -> Vec<BankItemRow> {
        let mut out: Vec<BankItemRow> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                slot.as_ref().map(|e| BankItemRow {
                    bag_slot: -1,
                    slot: i as i32,
                    item_path: e.item_path.clone(),
                    count: e.count as i32,
                })
            })
            .collect();
        for key in self.bag_keys() {
            for (i, cell) in self.bags[&key].iter().enumerate() {
                if let Some(e) = cell {
                    out.push(BankItemRow {
                        bag_slot: i32::from(key),
                        slot: i as i32,
                        item_path: e.item_path.clone(),
                        count: e.count as i32,
                    });
                }
            }
        }
        out
    }

    /// The whole vault in wire shape (`BankItemSnapshot`).
    pub fn to_snapshot(&self) -> VaultSnapshot {
        let entries = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                slot.as_ref()
                    .map(|e| (i as u32, e.item_path.clone(), e.count))
            })
            .collect();
        let mut bag_entries = Vec::new();
        for key in self.bag_keys() {
            for (i, cell) in self.bags[&key].iter().enumerate() {
                if let Some(e) = cell {
                    bag_entries.push((u32::from(key), i as u32, e.item_path.clone(), e.count));
                }
            }
        }
        VaultSnapshot {
            entries,
            bag_entries,
        }
    }

    /// Every stack in the vault, inside banked bags too, as (item path,
    /// count).
    pub fn all_stacks(&self) -> Vec<(String, u32)> {
        let inner_cells = self.bags.values().flat_map(|arr| arr.iter());
        self.slots
            .iter()
            .chain(inner_cells)
            .flatten()
            .map(|e| (e.item_path.clone(), e.count))
            .collect()
    }

    /// The vault's placer, for a quick deposit: put `count` of `item_path`
    /// wherever it goes, in the order `PlayerInventory::add_item_locating`
    /// uses. Top up same-item stacks (the vault's own slots, then inside
    /// banked bags, each capped at `items::max_stack`), then claim empty
    /// slots, then empty slots inside banked bags. A bag never lands inside a
    /// bag, and the shared vault places no NO DROP item. Returns `(touched
    /// cells, leftover)`: the leftover never left the caller, who keeps it.
    pub fn deposit(&mut self, item_path: &str, count: u32) -> (Vec<VaultCell>, u32) {
        let mut touched: Vec<VaultCell> = Vec::new();
        if item_path.is_empty() || self.refuses(item_path) {
            return (touched, count);
        }
        let cap = items::max_stack(item_path);
        let mut remaining = count;
        let bag_keys = self.bag_keys();
        // Pass 1 — top up existing same-item stacks.
        for (i, cell) in self.slots.iter_mut().enumerate() {
            if let Some(put) = top_up(cell, item_path, cap, &mut remaining) {
                if put > 0 {
                    touched.push(VaultCell::Slot(i));
                }
            }
        }
        for key in &bag_keys {
            let Some(arr) = self.bags.get_mut(key) else {
                continue;
            };
            for (i, cell) in arr.iter_mut().enumerate() {
                if let Some(put) = top_up(cell, item_path, cap, &mut remaining) {
                    if put > 0 {
                        touched.push(VaultCell::Inner(usize::from(*key), i));
                    }
                }
            }
        }
        // Pass 2 — claim empty slots, the vault's own first.
        for i in 0..self.slots.len() {
            if remaining == 0 {
                break;
            }
            if self.slots[i].is_none() {
                let put = remaining.min(cap);
                self.slots[i] = Some(InventoryEntry {
                    item_path: item_path.to_string(),
                    count: put,
                });
                remaining -= put;
                touched.push(VaultCell::Slot(i));
                self.sync_bag(i);
            }
        }
        if !is_bag_item(item_path) {
            for key in &bag_keys {
                let Some(arr) = self.bags.get_mut(key) else {
                    continue;
                };
                for (i, cell) in arr.iter_mut().enumerate() {
                    if remaining == 0 {
                        break;
                    }
                    if cell.is_none() {
                        let put = remaining.min(cap);
                        *cell = Some(InventoryEntry {
                            item_path: item_path.to_string(),
                            count: put,
                        });
                        remaining -= put;
                        touched.push(VaultCell::Inner(usize::from(*key), i));
                    }
                }
            }
        }
        (touched, remaining)
    }

    /// How many of `count` units of `item_path` a deposit would place. Asked
    /// of the real placer on a copy, so the answer and the placement cannot
    /// disagree (the `can_accept` rule): the caller takes exactly this many
    /// out of the inventory before depositing them.
    pub fn room_for(&self, item_path: &str, count: u32) -> u32 {
        let (_, leftover) = self.clone().deposit(item_path, count);
        count - leftover
    }

    fn cell_ref(&self, cell: VaultCell) -> Option<&Option<InventoryEntry>> {
        match cell {
            VaultCell::Slot(s) => self.slots.get(s),
            VaultCell::Inner(s, i) => u8::try_from(s)
                .ok()
                .and_then(|k| self.bags.get(&k))
                .and_then(|arr| arr.get(i)),
        }
    }

    fn cell_mut(&mut self, cell: VaultCell) -> Option<&mut Option<InventoryEntry>> {
        match cell {
            VaultCell::Slot(s) => self.slots.get_mut(s),
            VaultCell::Inner(s, i) => u8::try_from(s)
                .ok()
                .and_then(|k| self.bags.get_mut(&k))
                .and_then(|arr| arr.get_mut(i)),
        }
    }

    /// The entry in `cell`, if the cell exists and holds one.
    pub fn peek(&self, cell: VaultCell) -> Option<&InventoryEntry> {
        self.cell_ref(cell).and_then(|c| c.as_ref())
    }

    /// Remove the whole stack in `cell` for a quick withdraw, returning
    /// `(item_path, count)`. `None` for an empty or missing cell, and for a
    /// BAG: a bag leaves the vault only by `cursor_move`, which takes its
    /// contents along, so this can never orphan them.
    pub fn take(&mut self, cell: VaultCell) -> Option<(String, u32)> {
        if self.peek(cell).is_none_or(|e| is_bag_item(&e.item_path)) {
            return None;
        }
        self.cell_mut(cell)
            .and_then(|c| c.take())
            .map(|e| (e.item_path, e.count))
    }

    /// Put `count` of `item_path` straight back into `cell`, overwriting it:
    /// the refund of a withdraw the inventory had no room for. `take` just
    /// emptied that cell of at least this much, so it always fits and no
    /// stack cap applies. No-op for a missing cell or a zero count.
    pub fn restore(&mut self, cell: VaultCell, item_path: &str, count: u32) {
        if count == 0 {
            return;
        }
        if let Some(c) = self.cell_mut(cell) {
            *c = Some(InventoryEntry {
                item_path: item_path.to_string(),
                count,
            });
        }
    }

    /// The cursor grammar against one vault cell (PD_W0032): what a click on
    /// the cell does, by the same law as every pair of inventory slots.
    /// `to_cursor` lifts the cell into the hand; otherwise the hand is placed
    /// into the cell.
    ///
    /// * An empty hand lifts the stack; a held stack goes into an empty cell.
    /// * The same item merges up to its stack size, into the hand on a lift
    ///   and into the cell on a place; what does not fit stays where it was.
    /// * A different item swaps.
    ///
    /// A bag moves WITH its contents, which re-key between the vault slot and
    /// `CURSOR_BAG_KEY`. Two rules guard what enters the vault: a bag never
    /// goes into a banked bag's inner slot, and the shared vault takes no NO
    /// DROP item, loose or inside a bag.
    ///
    /// Every refusal is decided before anything moves, and what follows
    /// cannot fail, so a refused move leaves both stores exactly as they
    /// were: there is no half of a swap.
    pub fn cursor_move(
        &mut self,
        inv: &mut PlayerInventory,
        cell: VaultCell,
        to_cursor: bool,
    ) -> Result<VaultMove, MoveError> {
        enum Kind {
            Lift,
            Place,
            MergeIntoHand,
            MergeIntoCell,
            Swap,
        }
        let (slot, inner) = match cell {
            VaultCell::Slot(s) => (s, None),
            VaultCell::Inner(s, i) => (s, Some(i)),
        };
        if slot >= self.slots.len() {
            return Err(MoveError::VaultSlotOutOfRange);
        }
        if let Some(i) = inner {
            let arr = self.bags.get(&(slot as u8)).ok_or(MoveError::NoBankedBag)?;
            if i >= arr.len() {
                return Err(MoveError::BagSlotOutOfRange);
            }
        }
        let kind = match (to_cursor, self.peek(cell), inv.cursor.as_ref()) {
            (true, None, _) | (false, _, None) => return Err(MoveError::SourceEmpty),
            (true, Some(_), None) => Kind::Lift,
            (false, None, Some(_)) => Kind::Place,
            (_, Some(c), Some(h)) if c.item_path == h.item_path && !is_bag_item(&h.item_path) => {
                if to_cursor {
                    Kind::MergeIntoHand
                } else {
                    Kind::MergeIntoCell
                }
            }
            (_, Some(_), Some(_)) => Kind::Swap,
        };
        // On every kind but a lift and a merge into the hand, what the hand
        // holds enters the vault.
        if matches!(kind, Kind::Place | Kind::MergeIntoCell | Kind::Swap) {
            if let Some(held) = inv.cursor.as_ref() {
                if inner.is_some() && is_bag_item(&held.item_path) {
                    return Err(MoveError::BagInsideBag);
                }
                let entering = stack_with_contents(held, inv.bags.get(&CURSOR_BAG_KEY));
                if entering.iter().any(|(path, _)| self.refuses(path)) {
                    return Err(MoveError::NoDrop);
                }
            }
        }

        // Nothing below can fail.
        let key = slot as u8;
        let pre_held = inv.occupied_inner_slots(CURSOR_BAG_KEY);
        let held = inv.cursor.take();
        let in_cell = self.cell_mut(cell).and_then(|c| c.take());
        // A contents Vec travels with a BAG and with nothing else. An empty
        // one can be left under the hand's key by a hand that no longer
        // holds a bag; carried along with a loaf, it would be written over
        // the contents of the banked bag the loaf was placed into. So each
        // side's Vec is taken only for a bag (anything else there is dropped),
        // and only a vault slot, never an inner one, has a Vec to give.
        let is_bag =
            |e: &Option<InventoryEntry>| e.as_ref().is_some_and(|e| is_bag_item(&e.item_path));
        let held_vec = inv.bags.remove(&CURSOR_BAG_KEY).filter(|_| is_bag(&held));
        let cell_vec = if inner.is_none() {
            self.bags.remove(&key).filter(|_| is_bag(&in_cell))
        } else {
            None
        };
        let mut out = VaultMove::default();
        let (new_cell, new_cell_vec, new_held, new_held_vec) = match (kind, in_cell, held) {
            (Kind::Lift, Some(c), None) => {
                out.taken = stack_with_contents(&c, cell_vec.as_ref());
                (None, None, Some(c), cell_vec)
            }
            (Kind::Place, None, Some(h)) => {
                out.banked = stack_with_contents(&h, held_vec.as_ref());
                (Some(h), held_vec, None, None)
            }
            (Kind::MergeIntoHand, Some(c), Some(h)) => {
                let before = h.count;
                let (merged, leftover) = merge_capped(h, c);
                if merged.count > before {
                    out.taken = vec![(merged.item_path.clone(), merged.count - before)];
                }
                (leftover, cell_vec, Some(merged), held_vec)
            }
            (Kind::MergeIntoCell, Some(c), Some(h)) => {
                let before = c.count;
                let (merged, leftover) = merge_capped(c, h);
                if merged.count > before {
                    out.banked = vec![(merged.item_path.clone(), merged.count - before)];
                }
                (Some(merged), cell_vec, leftover, held_vec)
            }
            (Kind::Swap, Some(c), Some(h)) => {
                out.banked = stack_with_contents(&h, held_vec.as_ref());
                out.taken = stack_with_contents(&c, cell_vec.as_ref());
                (Some(h), held_vec, Some(c), cell_vec)
            }
            // `kind` was derived from these same two options, so no other
            // pairing exists; put everything back exactly as it was.
            (_, c, h) => (c, cell_vec, h, held_vec),
        };
        if let Some(c) = self.cell_mut(cell) {
            *c = new_cell;
        }
        if let (None, Some(v)) = (inner, new_cell_vec) {
            self.bags.insert(key, v);
        }
        inv.cursor = new_held;
        if let Some(v) = new_held_vec {
            inv.bags.insert(CURSOR_BAG_KEY, v);
        }
        if inner.is_none() {
            self.sync_bag(slot);
        }
        out.touched = vec![("cursor".to_string(), 0)];
        inv.push_inner_union(CURSOR_BAG_KEY, &pre_held, &mut out.touched);
        Ok(out)
    }
}

/// Top one cell up with `item_path` toward `cap`, taking from `remaining`.
/// `None` when the cell is not a stack of that item with room; otherwise how
/// many went in.
fn top_up(
    cell: &mut Option<InventoryEntry>,
    item_path: &str,
    cap: u32,
    remaining: &mut u32,
) -> Option<u32> {
    let entry = cell.as_mut()?;
    if entry.item_path != item_path || entry.count >= cap {
        return None;
    }
    let put = (*remaining).min(cap - entry.count);
    entry.count += put;
    *remaining -= put;
    Some(put)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerInventory {
    /// 8 base slots, parallel to the client's `Inventory.base_slots`.
    /// `None` is an empty slot.
    pub base: Vec<Option<InventoryEntry>>,
    /// Track 13.3 — paperdoll. Sparse map keyed by equip-slot index;
    /// only occupied slots have entries. Track 14.1 added the
    /// item-vs-slot validation enforced inside `equip_from_base`.
    pub equipment: HashMap<u8, InventoryEntry>,
    /// Track 14.3 — per-bag contents. Sparse map keyed by the
    /// base-slot index that holds the bag-typed item. Each Vec is
    /// sized at the bag's `bag_num_slots` (from the registry) at
    /// the moment the bag was placed; entries are `None` for empty
    /// slots. Removing the bag from `base` requires the
    /// corresponding Vec to be all-`None`; rejection happens in
    /// `move_across` / `move_base` before any mutation lands.
    pub bags: HashMap<u8, Vec<Option<InventoryEntry>>>,
    /// PD_W0027 — the EQ-style cursor slot: at most one stack "in
    /// hand", riding the mouse until placed. A real location
    /// (`"cursor"`) so it persists, weighs, and dies with you like
    /// any other slot. Filled by ground pickup (`LootToCursor`) and
    /// by `move_across` lifts; never by `add_item` auto-placement.
    pub cursor: Option<InventoryEntry>,
}

impl Default for PlayerInventory {
    fn default() -> Self {
        Self {
            base: vec![None; BASE_SLOT_COUNT],
            equipment: HashMap::new(),
            bags: HashMap::new(),
            cursor: None,
        }
    }
}

impl PlayerInventory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reconstruct from DB rows. Handles 'base' (Track 13.1),
    /// 'equip' (Track 13.3), and 'bag_<i>' (Track 14.3). Two-pass:
    /// base + equip first, then bag_<i> rows so each bag's parent
    /// is in place (and its capacity known via the registry's
    /// `bag_num_slots`) before its contents land. Out-of-range
    /// slots and rows for a non-existent / non-bag parent are
    /// silently dropped.
    pub fn from_rows(rows: &[InventoryRow]) -> Self {
        let mut inv = Self::default();
        // Pass 1 — base + equip; initialise bag Vecs for any
        // bag-typed base entries so pass 2's bag_<i> rows can land.
        for row in rows {
            if row.count <= 0 || row.item_path.is_empty() {
                continue;
            }
            match row.location.as_str() {
                "base" => {
                    let idx = row.slot as usize;
                    if idx >= BASE_SLOT_COUNT {
                        continue;
                    }
                    inv.base[idx] = Some(InventoryEntry {
                        item_path: row.item_path.clone(),
                        count: row.count as u32,
                    });
                    inv.ensure_bag_init(idx);
                }
                "equip" => {
                    if row.slot < 0 || row.slot >= EQUIP_SLOT_COUNT as i32 {
                        continue;
                    }
                    inv.equipment.insert(
                        row.slot as u8,
                        InventoryEntry {
                            item_path: row.item_path.clone(),
                            count: row.count as u32,
                        },
                    );
                }
                "cursor" => {
                    // PD_W0027 — the held stack. Slot index ignored
                    // (there is only one cursor); a duplicate row wins
                    // last, which cannot happen from our own writer.
                    // A bag-typed held item allocates its contents Vec
                    // so pass 2's bag_255 rows have somewhere to land
                    // (full bags ride the cursor since 2026-09-27).
                    if let Some(n) = items::bag_num_slots(&row.item_path) {
                        inv.bags
                            .entry(CURSOR_BAG_KEY)
                            .or_insert_with(|| vec![None; n as usize]);
                    }
                    inv.cursor = Some(InventoryEntry {
                        item_path: row.item_path.clone(),
                        count: row.count as u32,
                    });
                }
                _ => {} // bag_<i> rows handled below
            }
        }
        // Pass 2 — bag_<i> rows. Routes into the Vec initialised
        // by pass 1's `ensure_bag_init`. Out-of-range bag slots
        // (or rows pointing at a base slot that turned out not to
        // hold a bag) drop silently.
        for row in rows {
            if row.count <= 0 || row.item_path.is_empty() {
                continue;
            }
            let Some(base_idx) = parse_bag_location(&row.location) else {
                continue;
            };
            let Some(arr) = inv.bags.get_mut(&base_idx) else {
                continue;
            };
            let slot_idx = row.slot as usize;
            if row.slot < 0 || slot_idx >= arr.len() {
                continue;
            }
            arr[slot_idx] = Some(InventoryEntry {
                item_path: row.item_path.clone(),
                count: row.count as u32,
            });
        }
        inv
    }

    /// Project into DB rows for persistence. Only emits filled slots.
    /// Emits 'base' + 'equip' + 'bag_<i>' rows.
    pub fn to_rows(&self) -> Vec<InventoryRow> {
        let mut out = Vec::new();
        for (i, slot) in self.base.iter().enumerate() {
            if let Some(entry) = slot {
                out.push(InventoryRow {
                    location: "base".to_string(),
                    slot: i as i32,
                    item_path: entry.item_path.clone(),
                    count: entry.count as i32,
                });
            }
        }
        for (slot, entry) in self.equipment.iter() {
            out.push(InventoryRow {
                location: "equip".to_string(),
                slot: *slot as i32,
                item_path: entry.item_path.clone(),
                count: entry.count as i32,
            });
        }
        for (base_idx, arr) in self.bags.iter() {
            for (slot_idx, slot) in arr.iter().enumerate() {
                if let Some(entry) = slot {
                    out.push(InventoryRow {
                        location: format!("bag_{base_idx}"),
                        slot: slot_idx as i32,
                        item_path: entry.item_path.clone(),
                        count: entry.count as i32,
                    });
                }
            }
        }
        if let Some(entry) = &self.cursor {
            out.push(InventoryRow {
                location: "cursor".to_string(),
                slot: 0,
                item_path: entry.item_path.clone(),
                count: entry.count as i32,
            });
        }
        out
    }

    /// Track 13.2 / 14.3 — project to the wire shape used by
    /// `ServerWorldMsg::InventorySnapshot`. Parallel to `to_rows`
    /// but emits the protocol's (location, slot, item_path, count)
    /// tuple. Includes equip + bag_<i> entries.
    pub fn to_snapshot_entries(&self) -> Vec<(String, u32, String, u32)> {
        let mut out = Vec::new();
        for (i, slot) in self.base.iter().enumerate() {
            if let Some(entry) = slot {
                out.push((
                    "base".to_string(),
                    i as u32,
                    entry.item_path.clone(),
                    entry.count,
                ));
            }
        }
        for (slot, entry) in self.equipment.iter() {
            out.push((
                "equip".to_string(),
                *slot as u32,
                entry.item_path.clone(),
                entry.count,
            ));
        }
        for (base_idx, arr) in self.bags.iter() {
            for (slot_idx, slot) in arr.iter().enumerate() {
                if let Some(entry) = slot {
                    out.push((
                        format!("bag_{base_idx}"),
                        slot_idx as u32,
                        entry.item_path.clone(),
                        entry.count,
                    ));
                }
            }
        }
        if let Some(entry) = &self.cursor {
            out.push((
                "cursor".to_string(),
                0,
                entry.item_path.clone(),
                entry.count,
            ));
        }
        out
    }

    /// NO RENT: remove every NO RENT stack the character carries (base slots,
    /// worn gear, every bag including a held one, the cursor). Returns the
    /// stacks that went, (item path, count), for the ledger.
    pub fn purge_no_rent(&mut self) -> Vec<(String, u32)> {
        let doomed = |e: &InventoryEntry| super::items::is_no_rent(&e.item_path);
        let mut gone: Vec<(String, u32)> = Vec::new();
        for slot in self.base.iter_mut() {
            if slot.as_ref().is_some_and(doomed) {
                if let Some(e) = slot.take() {
                    gone.push((e.item_path, e.count));
                }
            }
        }
        let worn: Vec<u8> = self
            .equipment
            .iter()
            .filter(|(_, e)| doomed(e))
            .map(|(k, _)| *k)
            .collect();
        for k in worn {
            if let Some(e) = self.equipment.remove(&k) {
                gone.push((e.item_path, e.count));
            }
        }
        for arr in self.bags.values_mut() {
            for slot in arr.iter_mut() {
                if slot.as_ref().is_some_and(doomed) {
                    if let Some(e) = slot.take() {
                        gone.push((e.item_path, e.count));
                    }
                }
            }
        }
        if self.cursor.as_ref().is_some_and(doomed) {
            if let Some(e) = self.cursor.take() {
                gone.push((e.item_path, e.count));
            }
        }
        gone
    }

    /// Every item stack the player carries (equipped + base + inside bags + the
    /// cursor), flattened to (item_path, count) pairs. The death path uses
    /// `corpse_stacks`, which is this plus where each worn item was worn; the
    /// two must cover the same stacks. The cursor is included deliberately
    /// (PD_W0027): dying with an item in hand must strip it to the corpse like
    /// everything else, or holding an item would shelter it from the death
    /// penalty.
    pub fn all_stacks(&self) -> Vec<(String, u32)> {
        let mut out = Vec::new();
        for entry in self.base.iter().flatten() {
            out.push((entry.item_path.clone(), entry.count));
        }
        for entry in self.equipment.values() {
            out.push((entry.item_path.clone(), entry.count));
        }
        for arr in self.bags.values() {
            for entry in arr.iter().flatten() {
                out.push((entry.item_path.clone(), entry.count));
            }
        }
        if let Some(entry) = &self.cursor {
            out.push((entry.item_path.clone(), entry.count));
        }
        out
    }

    /// What goes onto a corpse at death: every stack `all_stacks` names, each
    /// with the equipment slot it was worn in (`None` if carried), so looting
    /// the corpse can put worn gear back on (corpse auto-re-equip). Worn gear
    /// comes first in paperdoll order, then the base slots, the bags by the
    /// base slot they sit in, and the cursor: a stable order for the corpse
    /// window.
    pub fn corpse_stacks(&self) -> Vec<(String, u32, Option<u8>)> {
        let mut out = Vec::new();
        let mut worn: Vec<(&u8, &InventoryEntry)> = self.equipment.iter().collect();
        worn.sort_by_key(|(slot, _)| **slot);
        for (slot, entry) in worn {
            out.push((entry.item_path.clone(), entry.count, Some(*slot)));
        }
        for entry in self.base.iter().flatten() {
            out.push((entry.item_path.clone(), entry.count, None));
        }
        let mut bag_keys: Vec<&u8> = self.bags.keys().collect();
        bag_keys.sort();
        for key in bag_keys {
            for entry in self.bags[key].iter().flatten() {
                out.push((entry.item_path.clone(), entry.count, None));
            }
        }
        if let Some(entry) = &self.cursor {
            out.push((entry.item_path.clone(), entry.count, None));
        }
        out
    }

    /// How many units the paperdoll slot `slot` holds (0 when empty): the
    /// arrows in the quiver, for the shot that needs one.
    pub fn equip_count(&self, slot: u8) -> u32 {
        self.equipment.get(&slot).map_or(0, |e| e.count)
    }

    /// Take ONE unit from paperdoll slot `slot` (a shot's arrow), emptying the
    /// slot when that was the last. Returns the item's path. The caller fans
    /// the slot's delta (`equipment.get(&slot)` afterwards) and queues the
    /// ledger row, as `decrement_at` callers do for the bags.
    pub fn take_one_from_equip(&mut self, slot: u8) -> Result<String, MoveError> {
        if slot >= EQUIP_SLOT_COUNT {
            return Err(MoveError::EquipSlotOutOfRange);
        }
        let entry = self
            .equipment
            .get_mut(&slot)
            .ok_or(MoveError::EquipSlotEmpty)?;
        let path = entry.item_path.clone();
        entry.count = entry.count.saturating_sub(1);
        if entry.count == 0 {
            self.equipment.remove(&slot);
        }
        Ok(path)
    }

    /// Corpse auto-re-equip: put `count` of `path` back on equipment `slot`,
    /// where it was worn at death, if the slot is in range, empty, and still
    /// takes the item (`items::is_equippable_in_slot`, the rule every equip
    /// uses). Returns false and touches nothing otherwise, and the caller
    /// places the item in the bags instead: gear never displaces what the
    /// player has put on since.
    pub fn restore_worn(&mut self, path: &str, count: u32, slot: u8) -> bool {
        if slot >= EQUIP_SLOT_COUNT
            || count == 0
            || self.equipment.contains_key(&slot)
            || !items::is_equippable_in_slot(path, slot)
        {
            return false;
        }
        self.equipment.insert(
            slot,
            InventoryEntry {
                item_path: path.to_string(),
                count,
            },
        );
        true
    }

    /// Corpse / resurrection Slice 1 — empty the entire inventory (equipped,
    /// base, bags), leaving the player naked. The caller re-runs
    /// `recompute_equipped_stats` to drop the gear bonuses and persists the now
    /// empty `character_items`.
    pub fn clear_all(&mut self) {
        for slot in self.base.iter_mut() {
            *slot = None;
        }
        self.equipment.clear();
        self.bags.clear();
        // PD_W0027 — the cursor strips with everything else. Missing this
        // line was a real item-dupe (playtest 2026-08-28): the death path
        // copies all_stacks() (cursor included) onto the corpse, then
        // cleared everything EXCEPT the hand — so the held item existed on
        // the corpse AND in the post-death snapshot, and the next
        // checkpoint made the copy durable.
        self.cursor = None;
    }

    /// Track 14.3 — sync `bags[base_idx]` against whatever sits in
    /// `base[base_idx]`. Called after every mutation that could
    /// change a base entry. If the base slot now holds a bag-typed
    /// item, allocate an empty Vec of the registry's
    /// `bag_num_slots` (or leave the existing Vec untouched — see
    /// the empty-required move rule). If it no longer holds a bag,
    /// drop the Vec.
    pub fn ensure_bag_init(&mut self, base_idx: usize) {
        let key = base_idx as u8;
        let Some(entry) = self.base.get(base_idx).and_then(|s| s.as_ref()) else {
            self.bags.remove(&key);
            return;
        };
        match items::bag_num_slots(&entry.item_path) {
            Some(n) => {
                self.bags
                    .entry(key)
                    .or_insert_with(|| vec![None; n as usize]);
            }
            None => {
                self.bags.remove(&key);
            }
        }
    }

    /// Returns `true` when the bag Vec under `key` has at least one
    /// occupied inner slot. Since full bags move with their contents
    /// (2026-09-27), the only remaining "must be empty" rules are
    /// selling a bag (tick/vendors.rs) and destroying/dropping one from the
    /// hand (`destroy_at`'s cursor arm).
    pub fn bag_key_is_nonempty(&self, key: u8) -> bool {
        match self.bags.get(&key) {
            Some(arr) => arr.iter().any(|s| s.is_some()),
            None => false,
        }
    }

    /// Occupied inner-slot indices of `bags[key]`. Used to emit delta
    /// coordinates for both sides of a bag re-key, so clients clear the
    /// old `bag_<k>` rows and learn the new ones.
    fn occupied_inner_slots(&self, key: u8) -> Vec<u32> {
        self.bags
            .get(&key)
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .filter(|(_, s)| s.is_some())
                    .map(|(i, _)| i as u32)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Append `bag_<key>` delta coordinates for the union of `pre` (the
    /// key's occupied inners BEFORE a move) and its occupied inners now.
    /// The union covers both spellings of a re-key: rows to clear and
    /// rows to fill. Callers append these AFTER the host (base/cursor)
    /// coordinates — the client re-inits a bag's contents Vec from the
    /// host delta, so inner deltas must land second.
    fn push_inner_union(&self, key: u8, pre: &[u32], touched: &mut Vec<(String, u32)>) {
        let mut set: Vec<u32> = pre.to_vec();
        for i in self.occupied_inner_slots(key) {
            if !set.contains(&i) {
                set.push(i);
            }
        }
        for i in set {
            touched.push((format!("bag_{key}"), i));
        }
    }

    /// Track 13.2 / 14.1 — drop `count` of `item_path` into the
    /// inventory, respecting per-item `max_stack` from the registry.
    ///
    /// Behaviour:
    /// * First tops up any existing same-item stacks up to `max_stack`.
    /// * Then claims empty slots, each starting a fresh stack capped
    ///   at `max_stack`.
    /// * Returns `(touched, leftover)` where `touched` is
    ///   `(location, slot)` pairs — `"base"` or `"bag_<i>"` — and
    ///   `leftover` is the amount that didn't fit. Empty `touched` +
    ///   nonzero `leftover` means nothing was placed (inventory full).
    ///
    /// Bags count (2026-09-09, playtest finding "Your bags are full"
    /// with two empty pouches carried): after the base slots, the same
    /// two passes run over every carried bag's inner slots, in bag-slot
    /// order for determinism. One standing ban: a BAG item never lands
    /// inside a bag, so bag-typed grants stop at the base slots.
    ///
    /// The leftover gives loot a refund path — the caller can push
    /// the remainder back into the loot bag rather than losing it.
    /// Unknown item paths (no registry entry) use `u32::MAX` for
    /// `max_stack`, preserving the legacy unlimited-stack behaviour
    /// for runtime-built items or anything not in items.toml yet.
    pub fn add_item_locating(
        &mut self,
        item_path: &str,
        count: u32,
    ) -> Result<(Vec<(String, u32)>, u32), MoveError> {
        if count == 0 {
            return Err(MoveError::ZeroCount);
        }
        if item_path.is_empty() {
            return Err(MoveError::EmptyItemPath);
        }
        let cap = items::max_stack(item_path);
        let mut remaining = count;
        let mut touched: Vec<(String, u32)> = Vec::new();
        // Snapshot the bag keys sorted — HashMap iteration order is
        // random, and grants must land deterministically. A bag riding
        // the cursor is excluded: nothing lands inside a held bag.
        let mut bag_keys: Vec<u8> = self.bags.keys().copied().collect();
        bag_keys.retain(|k| *k != CURSOR_BAG_KEY);
        bag_keys.sort_unstable();
        // Pass 1 — top up existing stacks: base first, then bag inners.
        for i in 0..BASE_SLOT_COUNT {
            if remaining == 0 {
                break;
            }
            if let Some(entry) = self.base[i].as_mut() {
                if entry.item_path == item_path && entry.count < cap {
                    let space = cap - entry.count;
                    let put = remaining.min(space);
                    entry.count = entry.count.saturating_add(put);
                    remaining -= put;
                    touched.push(("base".to_string(), i as u32));
                }
            }
        }
        for b in &bag_keys {
            if remaining == 0 {
                break;
            }
            let Some(arr) = self.bags.get_mut(b) else {
                continue;
            };
            for (si, slot) in arr.iter_mut().enumerate() {
                if remaining == 0 {
                    break;
                }
                if let Some(entry) = slot.as_mut() {
                    if entry.item_path == item_path && entry.count < cap {
                        let space = cap - entry.count;
                        let put = remaining.min(space);
                        entry.count = entry.count.saturating_add(put);
                        remaining -= put;
                        touched.push((format!("bag_{b}"), si as u32));
                    }
                }
            }
        }
        // Pass 2 — claim empty slots: base first...
        for i in 0..BASE_SLOT_COUNT {
            if remaining == 0 {
                break;
            }
            if self.base[i].is_none() {
                let put = remaining.min(cap);
                self.base[i] = Some(InventoryEntry {
                    item_path: item_path.to_string(),
                    count: put,
                });
                remaining -= put;
                touched.push(("base".to_string(), i as u32));
                // Track 14.3 — bag-typed loot needs its inner Vec
                // allocated so subsequent bag_<i> deltas have
                // somewhere to land.
                self.ensure_bag_init(i);
            }
        }
        // ...then empty bag inners. A held-nowhere bag item stops here:
        // bag-in-bag stays banned on every path.
        if remaining > 0 && !is_bag_item(item_path) {
            for b in &bag_keys {
                if remaining == 0 {
                    break;
                }
                let Some(arr) = self.bags.get_mut(b) else {
                    continue;
                };
                for (si, slot) in arr.iter_mut().enumerate() {
                    if remaining == 0 {
                        break;
                    }
                    if slot.is_none() {
                        let put = remaining.min(cap);
                        *slot = Some(InventoryEntry {
                            item_path: item_path.to_string(),
                            count: put,
                        });
                        remaining -= put;
                        touched.push((format!("bag_{b}"), si as u32));
                    }
                }
            }
        }
        Ok((touched, remaining))
    }

    /// Non-mutating pre-flight: would EVERY `(item_path, count)` grant fit in
    /// the base slots the way `add_item_locating` places them (same-item
    /// stacking, then empty slots at `max_stack`)? Compounds across the list —
    /// an earlier grant that claims a slot reduces room for a later one.
    ///
    /// Used by the quest turn-in (PD_W0024 slice B): the once-ever completion
    /// is recorded only if the reward will actually land, so a full bag rejects
    /// the turn-in (keep the quest, "make room and try again") rather than
    /// burning the completion with no item.
    pub fn can_accept(&self, grants: &[(String, u32)]) -> bool {
        // Clone-and-try against the REAL placer (2026-09-09, user call:
        // "have them both use the same system"). The old hand-rolled
        // base-only simulation here was a second implementation of
        // placement, and it drifted the moment the placer learned bags —
        // a quest turn-in would have kept refusing with pouch space free.
        // One implementation, one answer.
        let mut probe = self.clone();
        for (path, count) in grants {
            match probe.add_item_locating(path, *count) {
                Ok((_, 0)) => {}
                _ => return false,
            }
        }
        true
    }

    /// Banker slice 2 — read `(item_path, count)` at `(loc, slot)` without
    /// removing it. Supports `base`, `bag_<i>`, and (PD_W0027) `cursor`
    /// (equip is not a banking source). `None` if the location is
    /// unsupported or the slot is empty.
    pub fn peek_at(&self, loc: &str, slot: u32) -> Option<(String, u32)> {
        match parse_slot_ref(loc, slot).ok()? {
            SlotRefInt::Cursor => self.cursor.as_ref().map(|e| (e.item_path.clone(), e.count)),
            SlotRefInt::Base(s) => self
                .base
                .get(s)
                .and_then(|x| x.as_ref())
                .map(|e| (e.item_path.clone(), e.count)),
            SlotRefInt::Bag(b, s) => self
                .bags
                .get(&b)
                .and_then(|arr| arr.get(s))
                .and_then(|x| x.as_ref())
                .map(|e| (e.item_path.clone(), e.count)),
        }
    }

    /// Track 13.2.b — split `count` items off src into dst. Dst must
    /// be empty or hold the same item_path (merge); different
    /// item_paths are rejected (the legacy UI uses MoveItem for
    /// swaps). Src is reduced by `count`; if that empties it, the
    /// slot is cleared. Returns the touched slots so the caller
    /// fans one `InventoryDelta` per slot.
    pub fn split_base(
        &mut self,
        src: usize,
        dst: usize,
        count: u32,
    ) -> Result<Vec<usize>, MoveError> {
        if src >= BASE_SLOT_COUNT || dst >= BASE_SLOT_COUNT {
            return Err(MoveError::SlotOutOfRange);
        }
        if src == dst {
            return Err(MoveError::SameSlot);
        }
        if count == 0 {
            return Err(MoveError::ZeroCount);
        }
        let src_entry = self
            .base
            .get(src)
            .and_then(|s| s.as_ref())
            .ok_or(MoveError::SourceEmpty)?;
        if src_entry.count < count {
            return Err(MoveError::TooFewToSplit);
        }
        let src_path = src_entry.item_path.clone();
        // A bag is a stack of one, so "split one off" moves the whole bag, and
        // a split does not carry the contents with it: `ensure_bag_init` below
        // would drop them. MoveItem is how a full bag moves. Our client never
        // sends this; a modified one could, and would break the ledger's books.
        if self.bag_key_is_nonempty(src as u8) {
            return Err(MoveError::BagNotEmpty);
        }
        // Validate dst before mutating either slot.
        // Not collapsible, whatever clippy says: folding the stack check into
        // the guard sends a same-item stack under the cap to the `Some(_)` arm,
        // refusing every merge as a different item (clippy's own autofix did
        // exactly that on 2026-11-02; `split_base_into_same_path_merges`).
        #[allow(clippy::collapsible_match)]
        match self.base.get(dst).and_then(|s| s.as_ref()) {
            None => {} // empty dst — clean transfer.
            Some(existing) if existing.item_path == src_path => {
                // Merging must not build a stack larger than the item allows.
                // Rejected rather than clamped: a split names an explicit count,
                // so silently moving fewer than asked would be the confusing
                // option. The caller now resyncs on a rejection anyway.
                if existing.count.saturating_add(count) > items::max_stack(&src_path) {
                    return Err(MoveError::StackSizeExceeded);
                }
            }
            Some(_) => return Err(MoveError::DifferentItem),
        }
        // Apply: subtract from src (clear if zero) then add to dst.
        let src_now_zero;
        {
            let Some(src_entry_mut) = self.base[src].as_mut() else {
                return Err(MoveError::SourceEmpty);
            };
            src_entry_mut.count -= count;
            src_now_zero = src_entry_mut.count == 0;
        }
        if src_now_zero {
            self.base[src] = None;
        }
        match self.base[dst].as_mut() {
            Some(existing) => {
                existing.count = existing.count.saturating_add(count);
            }
            None => {
                self.base[dst] = Some(InventoryEntry {
                    item_path: src_path,
                    count,
                });
            }
        }
        // Track 14.3 — split can't change item type at either slot,
        // but ensure_bag_init keeps the bags map consistent if the
        // src stack went to zero (clears the bags entry that
        // shouldn't exist for a non-bag item anyway) and is cheap
        // to call defensively.
        self.ensure_bag_init(src);
        self.ensure_bag_init(dst);
        Ok(vec![src, dst])
    }

    /// Track 13.3 / 14.3 — unequip paperdoll slot `equip_slot`
    /// into base slot `dst`. If dst is occupied, the swap pushes
    /// the displaced base item into the paperdoll — which means
    /// it has to be equippable in that slot, OR the swap rejects
    /// (Track 14.3 hardening: stops bags or consumables from
    /// being pushed into the paperdoll via a swap unequip).
    pub fn unequip_to_base(
        &mut self,
        equip_slot: u8,
        dst: usize,
    ) -> Result<Vec<(&'static str, u32)>, MoveError> {
        if equip_slot >= EQUIP_SLOT_COUNT {
            return Err(MoveError::EquipSlotOutOfRange);
        }
        if dst >= BASE_SLOT_COUNT {
            return Err(MoveError::BaseSlotOutOfRange);
        }
        // Track 14.3 — if the swap would land an unsuitable item
        // (bag, consumable, mismatched gear type) in the paperdoll,
        // reject before any mutation.
        if let Some(existing) = self.base.get(dst).and_then(|s| s.as_ref()) {
            if !items::is_equippable_in_slot(&existing.item_path, equip_slot) {
                return Err(MoveError::BaseItemNotEquippableHere);
            }
        }
        let Some(equip_entry) = self.equipment.remove(&equip_slot) else {
            return Err(MoveError::EquipSlotEmpty);
        };
        let prev_base = self.base[dst].take();
        self.base[dst] = Some(equip_entry);
        if let Some(prev) = prev_base {
            self.equipment.insert(equip_slot, prev);
        }
        self.ensure_bag_init(dst);
        Ok(vec![("base", dst as u32), ("equip", equip_slot as u32)])
    }

    /// PD_W0027 slice 1.5 — lift a worn item straight onto the cursor
    /// (EQ's click-the-doll-with-an-empty-hand). No swap variant on
    /// purpose: a full hand routes through `equip_from_location("cursor")`
    /// instead, so an occupied cursor refuses here rather than guessing.
    pub fn unequip_to_cursor(
        &mut self,
        equip_slot: u8,
    ) -> Result<Vec<(&'static str, u32)>, MoveError> {
        if equip_slot >= EQUIP_SLOT_COUNT {
            return Err(MoveError::EquipSlotOutOfRange);
        }
        if self.cursor.is_some() {
            return Err(MoveError::CursorOccupied);
        }
        let Some(equip_entry) = self.equipment.remove(&equip_slot) else {
            return Err(MoveError::EquipSlotEmpty);
        };
        self.cursor = Some(equip_entry);
        Ok(vec![("cursor", 0), ("equip", equip_slot as u32)])
    }

    /// Track 15.1 — equip from any inventory location (base or bag
    /// inner). Generalisation of `equip_from_base`: the wire's
    /// `(src_location, src_slot)` can now address bag inner slots so
    /// the client doesn't need a base-bridge hop. Item-type validation
    /// reuses `items::is_equippable_in_slot`; swap pushes the
    /// previously-equipped item back into the same source location.
    pub fn equip_from_location(
        &mut self,
        src_loc: &str,
        src_slot: u32,
        equip_slot: u8,
    ) -> Result<Vec<(String, u32)>, MoveError> {
        if equip_slot >= EQUIP_SLOT_COUNT {
            return Err(MoveError::EquipSlotOutOfRange);
        }
        let src = parse_slot_ref(src_loc, src_slot)?;
        reject_held_bag_slot(&src)?;
        // Peek the src item to validate equippability before any mutation.
        let src_path = match src {
            SlotRefInt::Base(s) => match self.base.get(s).and_then(|e| e.as_ref()) {
                Some(e) => e.item_path.clone(),
                None => return Err(MoveError::SourceEmpty),
            },
            SlotRefInt::Bag(b, s) => {
                let arr = self.bags.get(&b).ok_or(MoveError::NoSourceBag)?;
                if s >= arr.len() {
                    return Err(MoveError::BagSlotOutOfRange);
                }
                match arr[s].as_ref() {
                    Some(e) => e.item_path.clone(),
                    None => return Err(MoveError::SourceEmpty),
                }
            }
            // PD_W0027 — equip straight from the hand (EQ's
            // click-the-paperdoll-while-holding). Swap pops the
            // previously-worn item onto the cursor.
            SlotRefInt::Cursor => match self.cursor.as_ref() {
                Some(e) => e.item_path.clone(),
                None => return Err(MoveError::SourceEmpty),
            },
        };
        if !items::is_equippable_in_slot(&src_path, equip_slot) {
            return Err(MoveError::NotEquippableHere);
        }
        // Take src, swap with paperdoll: whatever was worn goes back into
        // the slot the new piece came from.
        let src_cell = match src {
            SlotRefInt::Base(s) => &mut self.base[s],
            SlotRefInt::Bag(b, s) => &mut self.bags.get_mut(&b).ok_or(MoveError::NoSourceBag)?[s],
            SlotRefInt::Cursor => &mut self.cursor,
        };
        let Some(src_entry) = src_cell.take() else {
            return Err(MoveError::SourceEmpty);
        };
        if let Some(prev) = self.equipment.insert(equip_slot, src_entry) {
            *src_cell = Some(prev);
        }
        if let SlotRefInt::Base(s) = src {
            self.ensure_bag_init(s);
        }
        let touched_src = match src {
            SlotRefInt::Base(s) => ("base".to_string(), s as u32),
            SlotRefInt::Bag(b, s) => (format!("bag_{b}"), s as u32),
            SlotRefInt::Cursor => ("cursor".to_string(), 0),
        };
        Ok(vec![touched_src, ("equip".to_string(), equip_slot as u32)])
    }

    /// Track 15.1 — destroy `count` of the entry at `(location, slot)`
    /// outright (no loot bag, no recovery). `count == 0` removes the
    /// whole stack. Rejects bag-typed slots that still hold items (a
    /// bag must be emptied first). Returns the removed `(item_path,
    /// count)` so the caller can log + fan a single `InventoryDelta`
    /// for the touched slot. Shared by the DestroyItem and DropItem
    /// apply paths (DropItem additionally spawns a loot bag).
    pub fn destroy_at(
        &mut self,
        loc: &str,
        slot: u32,
        count: u32,
    ) -> Result<(String, u32), MoveError> {
        let parsed = parse_slot_ref(loc, slot)?;
        reject_held_bag_slot(&parsed)?;
        match parsed {
            SlotRefInt::Base(s) => {
                if self.bag_key_is_nonempty(s as u8) {
                    return Err(MoveError::BagNotEmptyToDestroy);
                }
                let entry = self
                    .base
                    .get_mut(s)
                    .and_then(|e| e.as_mut())
                    .ok_or(MoveError::SourceEmpty)?;
                let path = entry.item_path.clone();
                let to_remove = if count == 0 || count >= entry.count {
                    entry.count
                } else {
                    count
                };
                entry.count -= to_remove;
                if entry.count == 0 {
                    self.base[s] = None;
                }
                self.ensure_bag_init(s);
                Ok((path, to_remove))
            }
            SlotRefInt::Bag(b, s) => {
                let arr = self.bags.get_mut(&b).ok_or(MoveError::NoSourceBag)?;
                if s >= arr.len() {
                    return Err(MoveError::BagSlotOutOfRange);
                }
                let entry = arr[s].as_mut().ok_or(MoveError::SourceEmpty)?;
                let path = entry.item_path.clone();
                let to_remove = if count == 0 || count >= entry.count {
                    entry.count
                } else {
                    count
                };
                entry.count -= to_remove;
                if entry.count == 0 {
                    arr[s] = None;
                }
                Ok((path, to_remove))
            }
            // PD_W0027 — destroy / drop from the hand. This is the
            // escape hatch the design requires: a full-bags player can
            // always put a held item DOWN (DropItem shares this path).
            // Since full bags can ride the cursor (2026-09-27), a held
            // bag with contents refuses here — destroying it would
            // orphan the contents and dropping it would strand them.
            SlotRefInt::Cursor => {
                if self.bag_key_is_nonempty(CURSOR_BAG_KEY) {
                    return Err(MoveError::BagNotEmpty);
                }
                let entry = self.cursor.as_mut().ok_or(MoveError::SourceEmpty)?;
                let path = entry.item_path.clone();
                let to_remove = if count == 0 || count >= entry.count {
                    entry.count
                } else {
                    count
                };
                entry.count -= to_remove;
                if entry.count == 0 {
                    self.cursor = None;
                    // An empty bag's (empty) contents store goes with it.
                    self.bags.remove(&CURSOR_BAG_KEY);
                }
                Ok((path, to_remove))
            }
        }
    }

    /// Track 15.2 — consume one unit from `(location, slot)` for the
    /// use-consumable flow. Caller is responsible for validating the
    /// item is actually a consumable (`heal_on_use`, `is_food`,
    /// `is_drink`) before calling — this just performs the
    /// inventory mutation. Returns the consumed `item_path` so the
    /// apply phase can look up the effect deltas.
    pub fn decrement_at(&mut self, loc: &str, slot: u32) -> Result<String, MoveError> {
        let parsed = parse_slot_ref(loc, slot)?;
        reject_held_bag_slot(&parsed)?;
        match parsed {
            SlotRefInt::Base(s) => {
                let entry = self
                    .base
                    .get_mut(s)
                    .and_then(|e| e.as_mut())
                    .ok_or(MoveError::SourceEmpty)?;
                let path = entry.item_path.clone();
                entry.count -= 1;
                if entry.count == 0 {
                    self.base[s] = None;
                }
                self.ensure_bag_init(s);
                Ok(path)
            }
            SlotRefInt::Bag(b, s) => {
                let arr = self.bags.get_mut(&b).ok_or(MoveError::NoSourceBag)?;
                if s >= arr.len() {
                    return Err(MoveError::BagSlotOutOfRange);
                }
                let entry = arr[s].as_mut().ok_or(MoveError::SourceEmpty)?;
                let path = entry.item_path.clone();
                entry.count -= 1;
                if entry.count == 0 {
                    arr[s] = None;
                }
                Ok(path)
            }
            // PD_W0027 — eat / drink straight from the hand.
            SlotRefInt::Cursor => {
                let entry = self.cursor.as_mut().ok_or(MoveError::SourceEmpty)?;
                let path = entry.item_path.clone();
                entry.count -= 1;
                if entry.count == 0 {
                    self.cursor = None;
                }
                Ok(path)
            }
        }
    }

    /// PD_W0028 — park the held stack into the first EMPTY slot, without
    /// merging: an offered trade stack must stay one discrete stack the
    /// session can reference, so stack top-ups are deliberately skipped.
    /// Bags park to base only (bag-in-bag ban); a full bag's contents
    /// re-key with it via `move_cursor_to_base`. Returns the landing
    /// `(location, slot)` plus the touched-slot list for the delta fan.
    pub fn park_cursor_stack(&mut self) -> Result<((String, u32), Vec<(String, u32)>), MoveError> {
        let held = self.cursor.as_ref().ok_or(MoveError::SourceEmpty)?;
        let held_is_bag = is_bag_item(&held.item_path);
        for i in 0..BASE_SLOT_COUNT {
            if self.base[i].is_none() {
                let touched = self.move_cursor_to_base(i)?;
                return Ok((("base".to_string(), i as u32), touched));
            }
        }
        if !held_is_bag {
            let mut keys: Vec<u8> = self.bags.keys().copied().collect();
            keys.retain(|k| *k != CURSOR_BAG_KEY);
            keys.sort_unstable();
            for b in keys {
                let len = self.bags.get(&b).map(|a| a.len()).unwrap_or(0);
                for s in 0..len {
                    let empty = self
                        .bags
                        .get(&b)
                        .and_then(|a| a.get(s))
                        .map(|x| x.is_none())
                        .unwrap_or(false);
                    if empty {
                        let touched = self.move_cursor_to_bag(b, s)?;
                        return Ok(((format!("bag_{b}"), s as u32), touched));
                    }
                }
            }
        }
        Err(MoveError::BagsFull)
    }

    /// Track 13.2 / 14.3 — atomic move/swap between base slots.
    /// Move-to-empty is a clean transfer; move-to-occupied with the
    /// same item_path merges counts (capped); move-to-occupied with
    /// a different item_path is a swap.
    ///
    /// Full bags move WITH their contents (scope settled 2026-09-17):
    /// each bags-map entry follows its bag to wherever it lands, and a
    /// swap of two bags swaps their content Vecs. Bags never merge —
    /// they do not stack — so a same-path pair of bags swaps like any
    /// different pair. The returned deltas include both sides' occupied
    /// inner slots so clients clear the old `bag_<k>` rows and learn
    /// the new ones.
    pub fn move_base(&mut self, src: usize, dst: usize) -> Result<Vec<(String, u32)>, MoveError> {
        if src >= BASE_SLOT_COUNT || dst >= BASE_SLOT_COUNT {
            return Err(MoveError::SlotOutOfRange);
        }
        if src == dst {
            return Ok(Vec::new());
        }
        // Taking the source here is the existence check; nothing has
        // moved yet, so the refusal leaves the inventory as it was.
        let Some(src_entry) = self.base[src].take() else {
            return Err(MoveError::SourceEmpty);
        };
        let src_key = src as u8;
        let dst_key = dst as u8;
        let mut touched: Vec<(String, u32)> = vec![
            ("base".to_string(), src as u32),
            ("base".to_string(), dst as u32),
        ];
        let pre_src = self.occupied_inner_slots(src_key);
        let pre_dst = self.occupied_inner_slots(dst_key);
        // Pull both content Vecs out; they re-attach wherever their bag
        // lands below.
        let src_vec = self.bags.remove(&src_key);
        let dst_vec = self.bags.remove(&dst_key);
        let src_is_bag = is_bag_item(&src_entry.item_path);
        match self.base[dst].take() {
            None => {
                self.base[dst] = Some(src_entry);
                if let Some(v) = src_vec {
                    self.bags.insert(dst_key, v);
                }
            }
            Some(existing) if existing.item_path == src_entry.item_path && !src_is_bag => {
                let (merged, leftover) = merge_capped(existing, src_entry);
                self.base[dst] = Some(merged);
                // Anything over the stack cap stays where it came from.
                self.base[src] = leftover;
                // Non-bags never carry content Vecs; nothing to re-attach.
            }
            Some(existing) => {
                // Different item (or a pair of bags) — swap, contents
                // riding along on both sides.
                self.base[src] = Some(existing);
                self.base[dst] = Some(src_entry);
                if let Some(v) = src_vec {
                    self.bags.insert(dst_key, v);
                }
                if let Some(v) = dst_vec {
                    self.bags.insert(src_key, v);
                }
            }
        }
        self.ensure_bag_init(src);
        self.ensure_bag_init(dst);
        // Inner deltas after the hosts (see push_inner_union).
        self.push_inner_union(src_key, &pre_src, &mut touched);
        self.push_inner_union(dst_key, &pre_dst, &mut touched);
        Ok(touched)
    }

    /// Track 14.3 — move/swap/merge between two inner slots of the
    /// same bag (`bag_<i>` → `bag_<i>`). Same semantics as
    /// `move_base` minus the bag-empty rule (we're inside the bag,
    /// not moving the bag itself). Returns the touched
    /// `(location, slot)` tuples for the InventoryDelta fan.
    pub fn move_bag(
        &mut self,
        base_idx: usize,
        src: usize,
        dst: usize,
    ) -> Result<Vec<(String, u32)>, MoveError> {
        let key = base_idx as u8;
        let arr = self.bags.get_mut(&key).ok_or(MoveError::NoBagAtSlot)?;
        if src >= arr.len() || dst >= arr.len() {
            return Err(MoveError::BagSlotOutOfRange);
        }
        if src == dst {
            return Ok(Vec::new());
        }
        let src_entry = arr[src].take();
        let Some(src_entry) = src_entry else {
            return Err(MoveError::SourceEmpty);
        };
        let dst_entry = arr[dst].take();
        match dst_entry {
            None => {
                arr[dst] = Some(src_entry);
            }
            Some(existing) if existing.item_path == src_entry.item_path => {
                let (merged, leftover) = merge_capped(existing, src_entry);
                arr[dst] = Some(merged);
                arr[src] = leftover;
            }
            Some(existing) => {
                arr[src] = Some(existing);
                arr[dst] = Some(src_entry);
            }
        }
        let loc = format!("bag_{base_idx}");
        Ok(vec![(loc.clone(), src as u32), (loc, dst as u32)])
    }

    /// Track 14.3 — top-level move dispatch. Resolves the
    /// `(location, slot)` pair on each side and routes to the
    /// appropriate inner helper. Supports every combination of
    /// `"base"` and `"bag_<i>"`; `"equip"` locations stay on the
    /// dedicated `equip_from_base` / `unequip_to_base` paths.
    pub fn move_across(
        &mut self,
        src_loc: &str,
        src_slot: u32,
        dst_loc: &str,
        dst_slot: u32,
    ) -> Result<Vec<(String, u32)>, MoveError> {
        let src = parse_slot_ref(src_loc, src_slot)?;
        let dst = parse_slot_ref(dst_loc, dst_slot)?;
        reject_held_bag_slot(&src)?;
        reject_held_bag_slot(&dst)?;
        match (src, dst) {
            (SlotRefInt::Base(s), SlotRefInt::Base(d)) => self.move_base(s, d),
            (SlotRefInt::Bag(b1, s), SlotRefInt::Bag(b2, d)) if b1 == b2 => {
                self.move_bag(b1 as usize, s, d)
            }
            (SlotRefInt::Bag(b1, s), SlotRefInt::Bag(b2, d)) => self.move_bag_to_bag(b1, s, b2, d),
            (SlotRefInt::Base(s), SlotRefInt::Bag(base_idx, d)) => {
                self.move_base_to_bag(s, base_idx, d)
            }
            (SlotRefInt::Bag(base_idx, s), SlotRefInt::Base(d)) => {
                self.move_bag_to_base(base_idx, s, d)
            }
            // PD_W0027 — the cursor slot. Same move / merge-capped /
            // swap law as every other pair of slots.
            (SlotRefInt::Cursor, SlotRefInt::Cursor) => Ok(Vec::new()),
            (SlotRefInt::Base(s), SlotRefInt::Cursor) => self.move_base_to_cursor(s),
            (SlotRefInt::Cursor, SlotRefInt::Base(d)) => self.move_cursor_to_base(d),
            (SlotRefInt::Bag(base_idx, s), SlotRefInt::Cursor) => {
                self.move_bag_to_cursor(base_idx, s)
            }
            (SlotRefInt::Cursor, SlotRefInt::Bag(base_idx, d)) => {
                self.move_cursor_to_bag(base_idx, d)
            }
        }
    }

    /// PD_W0027 — lift a base slot onto the cursor. Full bags lift
    /// WITH their contents (2026-09-17 scope): the bags-map entry
    /// re-keys to `CURSOR_BAG_KEY` while held. A swap drops the held
    /// item into the vacated base slot (its own contents re-keying
    /// back the other way); bags never merge, so a same-path pair of
    /// bags swaps.
    fn move_base_to_cursor(&mut self, src: usize) -> Result<Vec<(String, u32)>, MoveError> {
        if src >= BASE_SLOT_COUNT {
            return Err(MoveError::BaseSlotOutOfRange);
        }
        let Some(src_entry) = self.base[src].take() else {
            return Err(MoveError::SourceEmpty);
        };
        let src_key = src as u8;
        let mut touched: Vec<(String, u32)> =
            vec![("base".to_string(), src as u32), ("cursor".to_string(), 0)];
        let pre_src = self.occupied_inner_slots(src_key);
        let pre_held = self.occupied_inner_slots(CURSOR_BAG_KEY);
        let src_vec = self.bags.remove(&src_key);
        let held_vec = self.bags.remove(&CURSOR_BAG_KEY);
        let src_is_bag = is_bag_item(&src_entry.item_path);
        match self.cursor.take() {
            None => {
                self.cursor = Some(src_entry);
                if let Some(v) = src_vec {
                    self.bags.insert(CURSOR_BAG_KEY, v);
                }
            }
            Some(held) if held.item_path == src_entry.item_path && !src_is_bag => {
                let (merged, leftover) = merge_capped(held, src_entry);
                self.cursor = Some(merged);
                self.base[src] = leftover;
            }
            Some(held) => {
                // Swap — the held item lands where the lifted one was,
                // each side's contents riding along.
                self.base[src] = Some(held);
                self.cursor = Some(src_entry);
                if let Some(v) = src_vec {
                    self.bags.insert(CURSOR_BAG_KEY, v);
                }
                if let Some(v) = held_vec {
                    self.bags.insert(src_key, v);
                }
            }
        }
        self.ensure_bag_init(src);
        // Inner deltas after the hosts (see push_inner_union).
        self.push_inner_union(src_key, &pre_src, &mut touched);
        self.push_inner_union(CURSOR_BAG_KEY, &pre_held, &mut touched);
        Ok(touched)
    }

    /// PD_W0027 — place the held item into a base slot. Mirrors
    /// `move_base`: merge caps at `max_stack` (overflow stays in
    /// hand), a different item swaps onto the cursor. Full bags place
    /// and swap WITH their contents (2026-09-17 scope), re-keying
    /// between `CURSOR_BAG_KEY` and the base slot; bags never merge.
    fn move_cursor_to_base(&mut self, dst: usize) -> Result<Vec<(String, u32)>, MoveError> {
        if dst >= BASE_SLOT_COUNT {
            return Err(MoveError::BaseSlotOutOfRange);
        }
        let Some(held) = self.cursor.take() else {
            return Err(MoveError::SourceEmpty);
        };
        let dst_key = dst as u8;
        let mut touched: Vec<(String, u32)> =
            vec![("cursor".to_string(), 0), ("base".to_string(), dst as u32)];
        let pre_held = self.occupied_inner_slots(CURSOR_BAG_KEY);
        let pre_dst = self.occupied_inner_slots(dst_key);
        let held_vec = self.bags.remove(&CURSOR_BAG_KEY);
        let dst_vec = self.bags.remove(&dst_key);
        let held_is_bag = is_bag_item(&held.item_path);
        match self.base[dst].take() {
            None => {
                self.base[dst] = Some(held);
                if let Some(v) = held_vec {
                    self.bags.insert(dst_key, v);
                }
            }
            Some(existing) if existing.item_path == held.item_path && !held_is_bag => {
                let (merged, leftover) = merge_capped(existing, held);
                self.base[dst] = Some(merged);
                self.cursor = leftover;
            }
            Some(existing) => {
                self.base[dst] = Some(held);
                self.cursor = Some(existing);
                if let Some(v) = held_vec {
                    self.bags.insert(dst_key, v);
                }
                if let Some(v) = dst_vec {
                    self.bags.insert(CURSOR_BAG_KEY, v);
                }
            }
        }
        self.ensure_bag_init(dst);
        // Inner deltas after the hosts (see push_inner_union).
        self.push_inner_union(dst_key, &pre_dst, &mut touched);
        self.push_inner_union(CURSOR_BAG_KEY, &pre_held, &mut touched);
        Ok(touched)
    }

    /// PD_W0027 — lift a bag inner slot onto the cursor. The one ban:
    /// a swap that would push a held BAG into the inner slot
    /// (bag-in-bag).
    fn move_bag_to_cursor(
        &mut self,
        base_idx: u8,
        src: usize,
    ) -> Result<Vec<(String, u32)>, MoveError> {
        if let Some(held) = &self.cursor {
            // Only a swap or merge can follow; pre-check the swap ban
            // before mutating anything.
            let arr = self.bags.get(&base_idx).ok_or(MoveError::NoSourceBag)?;
            let src_entry = arr
                .get(src)
                .and_then(|s| s.as_ref())
                .ok_or(MoveError::SourceEmpty)?;
            if held.item_path != src_entry.item_path && is_bag_item(&held.item_path) {
                return Err(MoveError::BagInsideBag);
            }
        }
        let arr = self.bags.get_mut(&base_idx).ok_or(MoveError::NoSourceBag)?;
        if src >= arr.len() {
            return Err(MoveError::BagSlotOutOfRange);
        }
        let src_entry = arr[src].take().ok_or(MoveError::SourceEmpty)?;
        match self.cursor.take() {
            None => {
                self.cursor = Some(src_entry);
            }
            Some(held) if held.item_path == src_entry.item_path => {
                let (merged, leftover) = merge_capped(held, src_entry);
                self.cursor = Some(merged);
                arr[src] = leftover;
            }
            Some(held) => {
                arr[src] = Some(held);
                self.cursor = Some(src_entry);
            }
        }
        Ok(vec![
            (format!("bag_{base_idx}"), src as u32),
            ("cursor".to_string(), 0),
        ])
    }

    /// PD_W0027 — place the held item into a bag inner slot. A held
    /// bag never goes inside a bag; swaps are safe in the other
    /// direction because inner items are never bags.
    fn move_cursor_to_bag(
        &mut self,
        base_idx: u8,
        dst: usize,
    ) -> Result<Vec<(String, u32)>, MoveError> {
        let held_path = match &self.cursor {
            Some(e) => e.item_path.clone(),
            None => return Err(MoveError::SourceEmpty),
        };
        if is_bag_item(&held_path) {
            return Err(MoveError::BagInsideBag);
        }
        let arr = self
            .bags
            .get_mut(&base_idx)
            .ok_or(MoveError::NoDestinationBag)?;
        if dst >= arr.len() {
            return Err(MoveError::BagSlotOutOfRange);
        }
        let Some(held) = self.cursor.take() else {
            return Err(MoveError::SourceEmpty);
        };
        match arr[dst].take() {
            None => {
                arr[dst] = Some(held);
            }
            Some(existing) if existing.item_path == held.item_path => {
                let (merged, leftover) = merge_capped(existing, held);
                arr[dst] = Some(merged);
                self.cursor = leftover;
            }
            Some(existing) => {
                arr[dst] = Some(held);
                self.cursor = Some(existing);
            }
        }
        Ok(vec![
            ("cursor".to_string(), 0),
            (format!("bag_{base_idx}"), dst as u32),
        ])
    }

    /// Track 14.3 — base → bag inner. Rejects bag-in-bag attempts
    /// (the src item must not itself be a bag). Same merge / swap
    /// semantics as the base ↔ base path; swap pushes the bag
    /// inner's old item back into the source base slot, which is
    /// safe (any item type can sit in base). `ensure_bag_init`
    /// runs against the source slot afterwards in case a bag was
    /// swapped out.
    fn move_base_to_bag(
        &mut self,
        src: usize,
        base_idx: u8,
        dst: usize,
    ) -> Result<Vec<(String, u32)>, MoveError> {
        if src >= BASE_SLOT_COUNT {
            return Err(MoveError::BaseSlotOutOfRange);
        }
        let src_path = match self.base.get(src).and_then(|s| s.as_ref()) {
            Some(e) => e.item_path.clone(),
            None => return Err(MoveError::SourceEmpty),
        };
        if is_bag_item(&src_path) {
            return Err(MoveError::BagInsideBag);
        }
        let arr = self
            .bags
            .get_mut(&base_idx)
            .ok_or(MoveError::NoDestinationBag)?;
        if dst >= arr.len() {
            return Err(MoveError::BagSlotOutOfRange);
        }
        let Some(src_entry) = self.base[src].take() else {
            return Err(MoveError::SourceEmpty);
        };
        let dst_entry = arr[dst].take();
        match dst_entry {
            None => {
                arr[dst] = Some(src_entry);
            }
            Some(existing) if existing.item_path == src_entry.item_path => {
                let (merged, leftover) = merge_capped(existing, src_entry);
                arr[dst] = Some(merged);
                self.base[src] = leftover;
            }
            Some(existing) => {
                // Swap — bag inner's old item goes back to base[src].
                self.base[src] = Some(existing);
                arr[dst] = Some(src_entry);
            }
        }
        self.ensure_bag_init(src);
        Ok(vec![
            ("base".to_string(), src as u32),
            (format!("bag_{base_idx}"), dst as u32),
        ])
    }

    /// Track 14.3 — bag inner → base. Inner items are never bags
    /// (see `move_base_to_bag`), so the only ban here is when a
    /// swap would push a bag from `base[dst]` back into the bag
    /// inner slot. Empty-bag-required-to-move rule on dst applies
    /// only when swapping a bag out — empty bag swap would land
    /// the bag in the inner slot which is bag-in-bag and rejected.
    fn move_bag_to_base(
        &mut self,
        base_idx: u8,
        src: usize,
        dst: usize,
    ) -> Result<Vec<(String, u32)>, MoveError> {
        if dst >= BASE_SLOT_COUNT {
            return Err(MoveError::BaseSlotOutOfRange);
        }
        let arr = self.bags.get_mut(&base_idx).ok_or(MoveError::NoSourceBag)?;
        if src >= arr.len() {
            return Err(MoveError::BagSlotOutOfRange);
        }
        // Inspect the swap target before pulling from the bag so we
        // can reject cleanly.
        if let Some(existing) = self.base.get(dst).and_then(|s| s.as_ref()) {
            if is_bag_item(&existing.item_path) {
                return Err(MoveError::BagIntoBagSlot);
            }
        }
        let src_entry = arr[src].take().ok_or(MoveError::SourceEmpty)?;
        let dst_entry = self.base[dst].take();
        match dst_entry {
            None => {
                self.base[dst] = Some(src_entry);
            }
            Some(existing) if existing.item_path == src_entry.item_path => {
                let (merged, leftover) = merge_capped(existing, src_entry);
                self.base[dst] = Some(merged);
                // Overflow goes back into the bag slot it came from.
                arr[src] = leftover;
            }
            Some(existing) => {
                // Swap — base[dst]'s item goes back to the bag inner.
                // (We've already verified it isn't a bag.)
                arr[src] = Some(existing);
                self.base[dst] = Some(src_entry);
            }
        }
        self.ensure_bag_init(dst);
        Ok(vec![
            (format!("bag_{base_idx}"), src as u32),
            ("base".to_string(), dst as u32),
        ])
    }

    /// Track 14.3 — bag inner → different bag inner. Neither side
    /// can hold a bag (bag-in-bag ban applies to both source and
    /// destination on swap). Same merge / swap semantics as the
    /// same-bag path.
    fn move_bag_to_bag(
        &mut self,
        src_base: u8,
        src_slot: usize,
        dst_base: u8,
        dst_slot: usize,
    ) -> Result<Vec<(String, u32)>, MoveError> {
        // `move_across` already sends two slots of one bag to `move_bag`.
        // Kept here because borrowing one bag twice below would panic: a
        // future caller that gets this wrong still moves the item right.
        if src_base == dst_base {
            return self.move_bag(src_base as usize, src_slot, dst_slot);
        }
        // Validate both sides before anything moves, in the order the
        // refusals have always been reported.
        let src_arr = self.bags.get(&src_base).ok_or(MoveError::NoSourceBag)?;
        if src_slot >= src_arr.len() {
            return Err(MoveError::SourceBagSlotOutOfRange);
        }
        if src_arr[src_slot].is_none() {
            return Err(MoveError::SourceEmpty);
        }
        let dst_arr = self
            .bags
            .get(&dst_base)
            .ok_or(MoveError::NoDestinationBag)?;
        if dst_slot >= dst_arr.len() {
            return Err(MoveError::DestinationBagSlotOutOfRange);
        }
        let [Some(src_arr), Some(dst_arr)] = self.bags.get_disjoint_mut([&src_base, &dst_base])
        else {
            return Err(MoveError::NoSourceBag);
        };
        let Some(src_entry) = src_arr[src_slot].take() else {
            return Err(MoveError::SourceEmpty);
        };
        match dst_arr[dst_slot].take() {
            None => {
                dst_arr[dst_slot] = Some(src_entry);
            }
            Some(existing) if existing.item_path == src_entry.item_path => {
                let (merged, leftover) = merge_capped(existing, src_entry);
                dst_arr[dst_slot] = Some(merged);
                src_arr[src_slot] = leftover;
            }
            Some(existing) => {
                dst_arr[dst_slot] = Some(src_entry);
                src_arr[src_slot] = Some(existing);
            }
        }
        Ok(vec![
            (format!("bag_{src_base}"), src_slot as u32),
            (format!("bag_{dst_base}"), dst_slot as u32),
        ])
    }

    /// Convenience wrapper used by the unit tests below. Returns
    /// `Err(MoveError::InventoryFull)` if any of `count` failed to land
    /// (partial mutations are NOT rolled back — call
    /// `add_item_locating` directly if you need finer control over
    /// the leftover).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn add_item(&mut self, item_path: &str, count: u32) -> Result<(), MoveError> {
        if count == 0 {
            return Ok(());
        }
        let (_, leftover) = self.add_item_locating(item_path, count)?;
        if leftover > 0 {
            return Err(MoveError::InventoryFull);
        }
        Ok(())
    }

    /// Whether the player holds at least one `item_path` anywhere: the base
    /// slots, the bags (a bag held on the cursor included), the cursor or
    /// worn. A vehicle stays only while its owner still holds its deed.
    pub fn holds(&self, item_path: &str) -> bool {
        let is = |e: &InventoryEntry| e.item_path == item_path && e.count > 0;
        self.base.iter().flatten().any(is)
            || self.bags.values().flatten().flatten().any(is)
            || self.cursor.as_ref().is_some_and(is)
            || self.equipment.values().any(is)
    }

    /// Track 13.2 will consume this when validating drop / split
    /// intents (server has to confirm the player actually has the
    /// claimed quantity before authorizing the move).
    #[allow(dead_code)]
    pub fn total_count_of(&self, item_path: &str) -> u32 {
        self.base
            .iter()
            .filter_map(|s| s.as_ref())
            .filter(|e| e.item_path == item_path)
            .map(|e| e.count)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The ammo slot (2026-11-13): a shot takes one arrow, the last empties the
    // slot, an empty slot has none to give, and the corpse puts arrows back
    // where they were worn (the slot is one of the ten the strip covers).
    #[test]
    fn the_quiver_gives_one_arrow_a_shot_until_empty() {
        const ARROWS: &str = "res://data/loot/items/arrow_bundle.tres";
        let mut inv = PlayerInventory::new();
        assert_eq!(inv.equip_count(AMMO_SLOT), 0);
        assert_eq!(
            inv.take_one_from_equip(AMMO_SLOT),
            Err(MoveError::EquipSlotEmpty)
        );
        inv.base[0] = Some(InventoryEntry {
            item_path: ARROWS.to_string(),
            count: 2,
        });
        assert!(
            inv.equip_from_location("base", 0, 0).is_err(),
            "arrows are not a weapon"
        );
        inv.equip_from_location("base", 0, AMMO_SLOT)
            .expect("arrows go into the ammo slot");
        assert_eq!(inv.equip_count(AMMO_SLOT), 2);
        assert_eq!(inv.take_one_from_equip(AMMO_SLOT), Ok(ARROWS.to_string()));
        assert_eq!(inv.equip_count(AMMO_SLOT), 1);
        assert_eq!(inv.take_one_from_equip(AMMO_SLOT), Ok(ARROWS.to_string()));
        assert_eq!(inv.equip_count(AMMO_SLOT), 0);
        assert!(
            !inv.equipment.contains_key(&AMMO_SLOT),
            "the last arrow empties the slot"
        );
        assert_eq!(
            inv.take_one_from_equip(AMMO_SLOT),
            Err(MoveError::EquipSlotEmpty)
        );
        assert_eq!(
            inv.take_one_from_equip(EQUIP_SLOT_COUNT),
            Err(MoveError::EquipSlotOutOfRange)
        );
        // Off the corpse, back into the quiver, five of them.
        assert!(inv.restore_worn(ARROWS, 5, AMMO_SLOT));
        assert_eq!(inv.equip_count(AMMO_SLOT), 5);
        assert!(
            !inv.restore_worn("res://data/loot/items/iron_short_sword.tres", 1, AMMO_SLOT),
            "a sword never lands in the quiver"
        );
    }

    // ── The item vaults (Banker slice 2, and the cursor grammar of PD_W0032) ──
    const VAULT_ITEM: &str = "res://data/loot/items/minor_healing_potion.tres"; // stack_size 10
    const WATER: &str = "res://data/loot/items/water_flask.tres"; // stack_size 20
    const NO_DROP_SHIRT: &str = "res://data/loot/items/ragged_shirt.tres";
    const NO_RENT_BREAD: &str = "res://data/loot/items/conjured_bread.tres";

    fn entry(path: &str, count: u32) -> Option<InventoryEntry> {
        Some(InventoryEntry {
            item_path: path.into(),
            count,
        })
    }

    fn at(v: &ItemVault, cell: VaultCell) -> Option<(&str, u32)> {
        v.peek(cell).map(|e| (e.item_path.as_str(), e.count))
    }

    fn held(inv: &PlayerInventory) -> Option<(&str, u32)> {
        inv.cursor.as_ref().map(|e| (e.item_path.as_str(), e.count))
    }

    /// A personal vault with a pouch in slot 3 holding bread and water.
    fn vault_with_a_full_pouch() -> ItemVault {
        ItemVault::from_rows(
            VaultKind::Personal,
            &[
                vault_row(-1, 3, POUCH, 1),
                vault_row(3, 0, BREAD, 5),
                vault_row(3, 2, WATER, 2),
            ],
        )
    }

    fn vault_row(bag_slot: i32, slot: i32, path: &str, count: i32) -> BankItemRow {
        BankItemRow {
            bag_slot,
            slot,
            item_path: path.into(),
            count,
        }
    }

    /// Every stack in both stores, summed by item: what no vault move may
    /// change.
    fn holdings(
        inv: &PlayerInventory,
        vault: &ItemVault,
    ) -> std::collections::BTreeMap<String, u64> {
        let mut out = std::collections::BTreeMap::new();
        for (path, count) in inv.all_stacks().into_iter().chain(vault.all_stacks()) {
            *out.entry(path).or_insert(0) += u64::from(count);
        }
        out
    }

    #[test]
    fn item_vault_rows_roundtrip_and_take() {
        let mut v = ItemVault::new(VaultKind::Personal);
        v.slots[0] = entry("a", 3);
        v.slots[2] = entry("b", 1);
        let v2 = ItemVault::from_rows(VaultKind::Personal, &v.to_rows());
        assert_eq!(at(&v2, VaultCell::Slot(0)), Some(("a", 3)));
        assert_eq!(at(&v2, VaultCell::Slot(2)), Some(("b", 1)));
        assert!(v2.peek(VaultCell::Slot(1)).is_none());
        let mut v3 = v2.clone();
        assert_eq!(v3.take(VaultCell::Slot(0)), Some(("a".to_string(), 3)));
        assert!(v3.peek(VaultCell::Slot(0)).is_none());
        assert_eq!(
            v3.take(VaultCell::Slot(0)),
            None,
            "second take on an empty slot is None"
        );
    }

    #[test]
    fn item_vault_from_rows_drops_out_of_range_and_empty() {
        let rows = vec![
            vault_row(-1, 0, "a", 2),
            vault_row(-1, 99, "b", 1), // out of range
            vault_row(-1, 1, "c", 0),  // empty
        ];
        let v = ItemVault::from_rows(VaultKind::Shared, &rows);
        assert_eq!(v.slots.len(), ACCOUNT_VAULT_SLOTS);
        assert_eq!(at(&v, VaultCell::Slot(0)), Some(("a", 2)));
        assert!(v.peek(VaultCell::Slot(1)).is_none());
    }

    #[test]
    fn item_vault_deposit_stacks_then_claims_slots() {
        // stack_size 10: 25 = one full stack of 10, another 10, then 5.
        let mut v = ItemVault::new(VaultKind::Personal);
        let (touched, leftover) = v.deposit(VAULT_ITEM, 25);
        assert_eq!(leftover, 0);
        assert_eq!(touched.len(), 3);
        assert_eq!(at(&v, VaultCell::Slot(0)), Some((VAULT_ITEM, 10)));
        assert_eq!(at(&v, VaultCell::Slot(1)), Some((VAULT_ITEM, 10)));
        assert_eq!(at(&v, VaultCell::Slot(2)), Some((VAULT_ITEM, 5)));
    }

    #[test]
    fn item_vault_room_caps_deposit_and_reports_leftover() {
        // A 2-slot vault holds at most 20 of a stack-10 item.
        let mut v = ItemVault::new(VaultKind::Shared);
        assert_eq!(v.room_for(VAULT_ITEM, 25), 20);
        assert_eq!(v.room_for(VAULT_ITEM, 7), 7);
        let (_t, leftover) = v.deposit(VAULT_ITEM, 25);
        assert_eq!(leftover, 5, "only 20 fit; 5 left over");
        assert_eq!(v.room_for(VAULT_ITEM, 25), 0, "full now");
    }

    #[test]
    fn a_banked_bag_round_trips_with_its_contents() {
        let v = vault_with_a_full_pouch();
        assert_eq!(at(&v, VaultCell::Slot(3)), Some((POUCH, 1)));
        assert_eq!(at(&v, VaultCell::Inner(3, 0)), Some((BREAD, 5)));
        assert_eq!(at(&v, VaultCell::Inner(3, 2)), Some((WATER, 2)));
        assert!(v.peek(VaultCell::Inner(3, 1)).is_none());
        let again = ItemVault::from_rows(VaultKind::Personal, &v.to_rows());
        assert_eq!(again, v, "rows carry the bag and what is inside it");
        let snap = v.to_snapshot();
        assert_eq!(snap.entries, vec![(3, POUCH.to_string(), 1)]);
        assert_eq!(
            snap.bag_entries,
            vec![(3, 0, BREAD.to_string(), 5), (3, 2, WATER.to_string(), 2)]
        );
    }

    #[test]
    fn vault_rows_for_a_bag_that_is_not_there_are_dropped() {
        let v = ItemVault::from_rows(
            VaultKind::Personal,
            &[
                vault_row(-1, 0, SWORD, 1),
                vault_row(0, 0, BREAD, 5), // slot 0 holds a sword, not a bag
                vault_row(5, 0, BREAD, 5), // slot 5 is empty
                vault_row(-1, 1, POUCH, 1),
                vault_row(1, 9, BREAD, 5), // past the pouch's four slots
                vault_row(1, 0, POUCH, 1), // a bag inside a bag
                vault_row(1, 1, WATER, 3),
            ],
        );
        assert_eq!(
            v.all_stacks().len(),
            3,
            "the sword, the pouch and the one row that fits it"
        );
        assert_eq!(at(&v, VaultCell::Inner(1, 1)), Some((WATER, 3)));
        assert!(v.peek(VaultCell::Inner(1, 0)).is_none());
    }

    #[test]
    fn the_vault_placer_fills_banked_bags_after_its_own_slots() {
        // The shared vault: two slots, one a pouch holding 15 bread.
        let mut v = ItemVault::from_rows(
            VaultKind::Shared,
            &[vault_row(-1, 0, POUCH, 1), vault_row(0, 1, BREAD, 15)],
        );
        // 20 a stack: 5 top up the stack in the pouch, 20 take the free vault
        // slot, then the pouch's three empty slots take 20 each.
        assert_eq!(v.room_for(BREAD, 500), 5 + 20 + 60);
        let (_, leftover) = v.deposit(BREAD, 30);
        assert_eq!(leftover, 0);
        assert_eq!(at(&v, VaultCell::Inner(0, 1)), Some((BREAD, 20)));
        assert_eq!(at(&v, VaultCell::Slot(1)), Some((BREAD, 20)));
        assert_eq!(at(&v, VaultCell::Inner(0, 0)), Some((BREAD, 5)));
        // A bag has only the vault's own slots to go to, and both are taken.
        assert_eq!(v.room_for(POUCH, 1), 0, "a bag never lands in a banked bag");
    }

    #[test]
    fn an_empty_hand_lifts_from_the_vault_and_a_held_stack_goes_into_an_empty_cell() {
        let mut v = ItemVault::new(VaultKind::Personal);
        v.slots[4] = entry(BREAD, 7);
        let mut inv = PlayerInventory::new();
        let before = holdings(&inv, &v);

        let lift = v
            .cursor_move(&mut inv, VaultCell::Slot(4), true)
            .expect("lift");
        assert_eq!(lift.taken, vec![(BREAD.to_string(), 7)]);
        assert!(lift.banked.is_empty());
        assert_eq!(lift.touched, vec![("cursor".to_string(), 0)]);
        assert_eq!(held(&inv), Some((BREAD, 7)));
        assert!(v.peek(VaultCell::Slot(4)).is_none());

        let place = v
            .cursor_move(&mut inv, VaultCell::Slot(9), false)
            .expect("place");
        assert_eq!(place.banked, vec![(BREAD.to_string(), 7)]);
        assert!(inv.cursor.is_none());
        assert_eq!(at(&v, VaultCell::Slot(9)), Some((BREAD, 7)));
        assert_eq!(holdings(&inv, &v), before);
    }

    #[test]
    fn a_click_on_an_occupied_vault_cell_swaps_the_two() {
        let mut v = ItemVault::new(VaultKind::Personal);
        v.slots[0] = entry(SWORD, 1);
        let mut inv = PlayerInventory::new();
        inv.cursor = entry(BREAD, 4);
        let before = holdings(&inv, &v);

        // Placing onto a different item swaps...
        let swap = v
            .cursor_move(&mut inv, VaultCell::Slot(0), false)
            .expect("swap");
        assert_eq!(swap.banked, vec![(BREAD.to_string(), 4)]);
        assert_eq!(swap.taken, vec![(SWORD.to_string(), 1)]);
        assert_eq!(held(&inv), Some((SWORD, 1)));
        assert_eq!(at(&v, VaultCell::Slot(0)), Some((BREAD, 4)));
        // ...and so does lifting with a different item already in hand.
        v.cursor_move(&mut inv, VaultCell::Slot(0), true)
            .expect("swap back");
        assert_eq!(held(&inv), Some((BREAD, 4)));
        assert_eq!(at(&v, VaultCell::Slot(0)), Some((SWORD, 1)));
        assert_eq!(holdings(&inv, &v), before);
    }

    #[test]
    fn the_same_item_merges_up_to_its_stack_size_and_the_rest_stays_put() {
        let mut v = ItemVault::new(VaultKind::Personal);
        v.slots[0] = entry(BREAD, 15);
        let mut inv = PlayerInventory::new();
        inv.cursor = entry(BREAD, 12);
        let before = holdings(&inv, &v);

        // Into the cell: 5 fit a stack of 20, 7 stay in hand.
        let place = v
            .cursor_move(&mut inv, VaultCell::Slot(0), false)
            .expect("merge into the cell");
        assert_eq!(place.banked, vec![(BREAD.to_string(), 5)]);
        assert!(place.taken.is_empty());
        assert_eq!(at(&v, VaultCell::Slot(0)), Some((BREAD, 20)));
        assert_eq!(held(&inv), Some((BREAD, 7)));

        // Into the hand: 13 fit, 7 stay in the cell.
        let lift = v
            .cursor_move(&mut inv, VaultCell::Slot(0), true)
            .expect("merge into the hand");
        assert_eq!(lift.taken, vec![(BREAD.to_string(), 13)]);
        assert_eq!(held(&inv), Some((BREAD, 20)));
        assert_eq!(at(&v, VaultCell::Slot(0)), Some((BREAD, 7)));

        // A full hand takes nothing more: the move happens and changes nothing.
        let none = v
            .cursor_move(&mut inv, VaultCell::Slot(0), true)
            .expect("a merge with no room");
        assert!(!none.moved());
        assert_eq!(holdings(&inv, &v), before);
    }

    #[test]
    fn a_bag_moves_between_the_hand_and_the_vault_with_its_contents() {
        let mut v = vault_with_a_full_pouch();
        let mut inv = PlayerInventory::new();
        let before = holdings(&inv, &v);

        // Lift: the pouch is in hand and its contents under CURSOR_BAG_KEY.
        let lift = v
            .cursor_move(&mut inv, VaultCell::Slot(3), true)
            .expect("lift the pouch");
        assert_eq!(
            lift.taken,
            vec![
                (POUCH.to_string(), 1),
                (BREAD.to_string(), 5),
                (WATER.to_string(), 2)
            ]
        );
        assert_eq!(
            lift.touched,
            vec![
                ("cursor".to_string(), 0),
                (format!("bag_{CURSOR_BAG_KEY}"), 0),
                (format!("bag_{CURSOR_BAG_KEY}"), 2),
            ],
            "the hand first, then the held bag's inner slots"
        );
        assert_eq!(held(&inv), Some((POUCH, 1)));
        assert_eq!(
            inv.bags.get(&CURSOR_BAG_KEY).map(|a| a[0].clone()),
            Some(entry(BREAD, 5))
        );
        assert!(v.bags.is_empty(), "nothing of the bag stays behind");
        assert!(v.all_stacks().is_empty());
        assert_eq!(holdings(&inv, &v), before);

        // Place into another slot: the contents follow to that slot's key.
        let place = v
            .cursor_move(&mut inv, VaultCell::Slot(7), false)
            .expect("place the pouch");
        assert_eq!(place.banked.len(), 3);
        assert!(inv.cursor.is_none());
        assert!(!inv.bags.contains_key(&CURSOR_BAG_KEY));
        assert_eq!(at(&v, VaultCell::Inner(7, 0)), Some((BREAD, 5)));
        assert_eq!(at(&v, VaultCell::Inner(7, 2)), Some((WATER, 2)));
        assert!(!v.bags.contains_key(&3));
        assert_eq!(holdings(&inv, &v), before);
    }

    #[test]
    fn two_bags_swap_with_their_own_contents() {
        let mut v = vault_with_a_full_pouch();
        let mut inv = PlayerInventory::new();
        inv.cursor = entry(POUCH, 1);
        inv.bags
            .insert(CURSOR_BAG_KEY, vec![None, entry(SWORD, 1), None, None]);
        let before = holdings(&inv, &v);

        // Bags never merge, whichever way the click goes.
        let swap = v
            .cursor_move(&mut inv, VaultCell::Slot(3), false)
            .expect("swap the pouches");
        assert_eq!(
            swap.banked,
            vec![(POUCH.to_string(), 1), (SWORD.to_string(), 1)]
        );
        assert_eq!(swap.taken.len(), 3);
        assert_eq!(at(&v, VaultCell::Inner(3, 1)), Some((SWORD, 1)));
        assert!(v.peek(VaultCell::Inner(3, 0)).is_none());
        assert_eq!(
            inv.bags.get(&CURSOR_BAG_KEY),
            Some(&vec![entry(BREAD, 5), None, entry(WATER, 2), None])
        );
        // Every inner slot either bag had filled is re-sent, so the client
        // clears what left the hand and learns what came into it.
        let mut inner: Vec<u32> = swap.touched[1..].iter().map(|(_, s)| *s).collect();
        inner.sort_unstable();
        assert_eq!(inner, vec![0, 1, 2]);
        assert_eq!(holdings(&inv, &v), before);
    }

    #[test]
    fn a_banked_bags_inner_slots_follow_the_same_law() {
        let mut v = vault_with_a_full_pouch();
        let mut inv = PlayerInventory::new();
        let before = holdings(&inv, &v);

        v.cursor_move(&mut inv, VaultCell::Inner(3, 0), true)
            .expect("lift from inside the pouch");
        assert_eq!(held(&inv), Some((BREAD, 5)));
        // Onto the water: a swap.
        v.cursor_move(&mut inv, VaultCell::Inner(3, 2), false)
            .expect("swap inside the pouch");
        assert_eq!(held(&inv), Some((WATER, 2)));
        assert_eq!(at(&v, VaultCell::Inner(3, 2)), Some((BREAD, 5)));
        // Into an empty inner slot.
        v.cursor_move(&mut inv, VaultCell::Inner(3, 1), false)
            .expect("place inside the pouch");
        assert!(inv.cursor.is_none());
        assert_eq!(at(&v, VaultCell::Inner(3, 1)), Some((WATER, 2)));
        assert_eq!(holdings(&inv, &v), before);
    }

    /// An empty contents store left under the hand's key (by a hand that held
    /// an empty bag and no longer does) must never be carried into the vault
    /// with something that is not a bag: placed into a banked bag's inner
    /// slot, it used to replace that bag's contents with nothing.
    #[test]
    fn a_stale_hand_store_never_overwrites_a_banked_bag() {
        for (cell, to_cursor) in [
            (VaultCell::Inner(3, 1), false), // into an empty inner slot
            (VaultCell::Inner(3, 0), false), // onto the bread inside: a swap
            (VaultCell::Slot(3), false),     // onto the pouch itself: a swap
            (VaultCell::Slot(0), false),     // into an empty vault slot
        ] {
            let mut v = vault_with_a_full_pouch();
            let mut inv = PlayerInventory::new();
            inv.cursor = entry(SWORD, 1);
            inv.bags.insert(CURSOR_BAG_KEY, vec![None; 4]);
            let before = holdings(&inv, &v);
            v.cursor_move(&mut inv, cell, to_cursor).expect("the click");
            assert_eq!(holdings(&inv, &v), before, "after {cell:?}");
            if inv.cursor.as_ref().is_none_or(|e| e.item_path != POUCH) {
                assert!(
                    !inv.bags.contains_key(&CURSOR_BAG_KEY),
                    "no store stays under a hand without a bag, after {cell:?}"
                );
            }
        }
        // And the hand leaves none behind when an empty held bag is destroyed.
        let mut inv = PlayerInventory::new();
        inv.cursor = entry(POUCH, 1);
        inv.bags.insert(CURSOR_BAG_KEY, vec![None; 4]);
        inv.destroy_at("cursor", 0, 0)
            .expect("destroy the empty pouch");
        assert!(inv.cursor.is_none() && !inv.bags.contains_key(&CURSOR_BAG_KEY));
    }

    #[test]
    fn a_bag_never_goes_inside_a_banked_bag() {
        let mut v = vault_with_a_full_pouch();
        let mut inv = PlayerInventory::new();
        inv.cursor = entry(POUCH, 1);
        inv.bags.insert(CURSOR_BAG_KEY, vec![None; 4]);
        let (v0, inv0) = (v.clone(), inv.clone());
        for (cell, to_cursor) in [
            (VaultCell::Inner(3, 1), false), // into an empty inner slot
            (VaultCell::Inner(3, 0), false), // onto the bread: a swap
            (VaultCell::Inner(3, 0), true),  // lifting the bread: a swap
        ] {
            assert_eq!(
                v.cursor_move(&mut inv, cell, to_cursor),
                Err(MoveError::BagInsideBag)
            );
            assert_eq!((&v, &inv), (&v0, &inv0), "a refusal moves nothing");
        }
    }

    #[test]
    fn the_shared_vault_takes_no_no_drop_item_loose_or_inside_a_bag() {
        let mut shared = ItemVault::from_rows(
            VaultKind::Shared,
            &[vault_row(-1, 0, POUCH, 1), vault_row(0, 0, BREAD, 3)],
        );
        // Loose, in hand.
        let mut inv = PlayerInventory::new();
        inv.cursor = entry(NO_DROP_SHIRT, 1);
        let (v0, inv0) = (shared.clone(), inv.clone());
        for (cell, to_cursor) in [
            (VaultCell::Slot(1), false),     // an empty slot
            (VaultCell::Slot(0), false),     // onto the pouch: a swap
            (VaultCell::Slot(0), true),      // lifting the pouch: a swap
            (VaultCell::Inner(0, 1), false), // into the banked pouch
            (VaultCell::Inner(0, 0), true),  // lifting from it: a swap
        ] {
            assert_eq!(
                shared.cursor_move(&mut inv, cell, to_cursor),
                Err(MoveError::NoDrop)
            );
            assert_eq!((&shared, &inv), (&v0, &inv0), "a refusal moves nothing");
        }
        // Inside a held bag: the bag is refused for what it carries.
        let mut inv = PlayerInventory::new();
        inv.cursor = entry(POUCH, 1);
        inv.bags.insert(
            CURSOR_BAG_KEY,
            vec![entry(BREAD, 1), None, entry(NO_DROP_SHIRT, 1), None],
        );
        let inv0 = inv.clone();
        for (cell, to_cursor) in [(VaultCell::Slot(1), false), (VaultCell::Slot(0), true)] {
            assert_eq!(
                shared.cursor_move(&mut inv, cell, to_cursor),
                Err(MoveError::NoDrop)
            );
            assert_eq!((&shared, &inv), (&v0, &inv0), "a refusal moves nothing");
        }
        // The placer refuses it too.
        assert_eq!(shared.room_for(NO_DROP_SHIRT, 1), 0);
        assert_eq!(shared.deposit(NO_DROP_SHIRT, 1), (Vec::new(), 1));
        assert_eq!(shared, v0);
        // The character's own vault takes it, loose and in the bag.
        let mut own = ItemVault::new(VaultKind::Personal);
        own.cursor_move(&mut inv, VaultCell::Slot(0), false)
            .expect("the bag into the character's own vault");
        assert_eq!(at(&own, VaultCell::Inner(0, 2)), Some((NO_DROP_SHIRT, 1)));
        assert_eq!(own.room_for(NO_DROP_SHIRT, 1), 1);
    }

    #[test]
    fn a_vault_click_on_nothing_is_refused_and_moves_nothing() {
        let mut v = vault_with_a_full_pouch();
        let mut inv = PlayerInventory::new();
        let (v0, inv0) = (v.clone(), inv.clone());
        for (cell, to_cursor, want) in [
            (VaultCell::Slot(0), true, MoveError::SourceEmpty), // nothing to lift
            (VaultCell::Slot(0), false, MoveError::SourceEmpty), // nothing held
            (VaultCell::Inner(3, 1), true, MoveError::SourceEmpty),
            (VaultCell::Slot(10), true, MoveError::VaultSlotOutOfRange),
            (
                VaultCell::Slot(usize::MAX),
                false,
                MoveError::VaultSlotOutOfRange,
            ),
            (VaultCell::Inner(0, 0), true, MoveError::NoBankedBag), // no bag there
            (VaultCell::Inner(3, 4), true, MoveError::BagSlotOutOfRange),
            (
                VaultCell::Inner(300, 0),
                true,
                MoveError::VaultSlotOutOfRange,
            ),
        ] {
            assert_eq!(v.cursor_move(&mut inv, cell, to_cursor), Err(want));
            assert_eq!((&v, &inv), (&v0, &inv0));
        }
    }

    #[test]
    fn the_quick_withdraw_never_takes_a_bag() {
        let mut v = vault_with_a_full_pouch();
        let v0 = v.clone();
        assert_eq!(
            v.take(VaultCell::Slot(3)),
            None,
            "a bag leaves by the hand, with its contents"
        );
        assert_eq!(v, v0);
        // What is inside it comes out a stack at a time, and an overflow goes
        // back where it was.
        assert_eq!(v.take(VaultCell::Inner(3, 0)), Some((BREAD.to_string(), 5)));
        v.restore(VaultCell::Inner(3, 0), BREAD, 2);
        assert_eq!(at(&v, VaultCell::Inner(3, 0)), Some((BREAD, 2)));
        assert_eq!(v.take(VaultCell::Inner(3, 9)), None);
    }

    #[test]
    fn no_rent_is_purged_inside_a_banked_bag() {
        let mut v = ItemVault::from_rows(
            VaultKind::Personal,
            &[
                vault_row(-1, 0, NO_RENT_BREAD, 4),
                vault_row(-1, 1, POUCH, 1),
                vault_row(1, 0, NO_RENT_BREAD, 6),
                vault_row(1, 1, BREAD, 2),
            ],
        );
        let mut gone = v.purge_no_rent();
        gone.sort();
        assert_eq!(
            gone,
            vec![
                (NO_RENT_BREAD.to_string(), 4),
                (NO_RENT_BREAD.to_string(), 6)
            ]
        );
        assert_eq!(
            v.all_stacks().len(),
            2,
            "the pouch and the ordinary bread stay"
        );
    }

    /// The whole vault is sent after a change, so its largest form has to stay
    /// a small message: every slot the largest bag in the game, every inner
    /// slot the longest item path. Fails when a bag big enough to matter is
    /// added, which is the day to send a vault in parts.
    #[test]
    fn the_largest_vault_snapshot_is_a_small_message() {
        let all = items::all_paths();
        let (bag, bag_slots) = all
            .iter()
            .filter_map(|p| items::bag_num_slots(p).map(|n| (*p, n)))
            .max_by_key(|(_, n)| *n)
            .expect("the registry has a bag");
        let longest = all
            .iter()
            .max_by_key(|p| p.len())
            .expect("the registry has items");
        let mut v = ItemVault::new(VaultKind::Personal);
        for s in 0..v.slots.len() {
            v.slots[s] = entry(bag, 1);
            v.bags
                .insert(s as u8, vec![entry(longest, u32::MAX); bag_slots as usize]);
        }
        let snap = v.to_snapshot();
        let bytes: usize = snap
            .entries
            .iter()
            .map(|(_, p, _)| p.len() + 16)
            .chain(snap.bag_entries.iter().map(|(_, _, p, _)| p.len() + 24))
            .sum();
        assert!(
            bytes < 8 * 1024,
            "a full vault is {bytes} bytes on the wire (an upper bound); the system channel holds 64 KiB"
        );
    }

    #[test]
    fn default_has_eight_empty_slots() {
        let inv = PlayerInventory::new();
        assert_eq!(inv.base.len(), BASE_SLOT_COUNT);
        assert!(inv.base.iter().all(|s| s.is_none()));
    }

    #[test]
    fn add_item_uses_first_empty_slot() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 3)
            .expect("first add");
        assert_eq!(
            inv.base[0].as_ref().unwrap().item_path,
            "res://items/cloth.tres"
        );
        assert_eq!(inv.base[0].as_ref().unwrap().count, 3);
        assert!(inv.base[1].is_none());
    }

    #[test]
    fn add_item_stacks_same_path() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 3).unwrap();
        inv.add_item("res://items/cloth.tres", 5).unwrap();
        assert_eq!(inv.total_count_of("res://items/cloth.tres"), 8);
        assert!(
            inv.base[1].is_none(),
            "second add stacks; doesn't claim a new slot"
        );
    }

    #[test]
    fn add_item_picks_fresh_slot_when_different() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 3).unwrap();
        inv.add_item("res://items/iron.tres", 2).unwrap();
        assert_eq!(
            inv.base[0].as_ref().unwrap().item_path,
            "res://items/cloth.tres"
        );
        assert_eq!(
            inv.base[1].as_ref().unwrap().item_path,
            "res://items/iron.tres"
        );
    }

    #[test]
    fn add_item_errors_when_full_with_all_distinct_paths() {
        let mut inv = PlayerInventory::new();
        for i in 0..BASE_SLOT_COUNT {
            inv.add_item(&format!("res://items/i{i}.tres"), 1).unwrap();
        }
        let err = inv.add_item("res://items/overflow.tres", 1);
        assert!(err.is_err());
    }

    #[test]
    fn roundtrip_via_rows() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 4).unwrap();
        inv.add_item("res://items/iron.tres", 7).unwrap();
        let rows = inv.to_rows();
        assert_eq!(rows.len(), 2);
        let restored = PlayerInventory::from_rows(&rows);
        assert_eq!(
            restored.base[0].as_ref().unwrap().item_path,
            "res://items/cloth.tres"
        );
        assert_eq!(restored.base[0].as_ref().unwrap().count, 4);
        assert_eq!(restored.base[1].as_ref().unwrap().count, 7);
    }

    #[test]
    fn split_base_carves_off_count() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 10).unwrap();
        let touched = inv.split_base(0, 5, 3).expect("split");
        assert_eq!(touched, vec![0, 5]);
        assert_eq!(inv.base[0].as_ref().unwrap().count, 7);
        assert_eq!(
            inv.base[5].as_ref().unwrap().item_path,
            "res://items/cloth.tres"
        );
        assert_eq!(inv.base[5].as_ref().unwrap().count, 3);
    }

    #[test]
    fn split_base_into_same_path_merges() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 10).unwrap();
        // Manually place a second stack of cloth at slot 2.
        inv.base[2] = Some(InventoryEntry {
            item_path: "res://items/cloth.tres".into(),
            count: 4,
        });
        inv.split_base(0, 2, 3).expect("split merges");
        assert_eq!(inv.base[2].as_ref().unwrap().count, 7);
        assert_eq!(inv.base[0].as_ref().unwrap().count, 7);
    }

    #[test]
    fn split_base_rejects_different_item_at_dst() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 5).unwrap();
        inv.add_item("res://items/iron.tres", 2).unwrap();
        let err = inv.split_base(0, 1, 1);
        assert!(err.is_err(), "different item paths must reject split");
        assert_eq!(
            inv.base[0].as_ref().unwrap().count,
            5,
            "src unchanged on reject"
        );
        assert_eq!(
            inv.base[1].as_ref().unwrap().count,
            2,
            "dst unchanged on reject"
        );
    }

    #[test]
    fn split_base_full_carve_empties_src() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 5).unwrap();
        inv.split_base(0, 7, 5).expect("split-all");
        assert!(inv.base[0].is_none(), "src empty after full carve");
        assert_eq!(inv.base[7].as_ref().unwrap().count, 5);
    }

    // `destroy_at` is the shared base/bag removal primitive behind both
    // the DestroyItem and DropItem apply paths; these cover its base-slot
    // arithmetic (the bag path is covered by destroy_at_rejects_non_empty_bag).
    #[test]
    fn destroy_at_base_partial_keeps_residual() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 10).unwrap();
        let (path, removed) = inv.destroy_at("base", 0, 3).expect("remove");
        assert_eq!(path, "res://items/cloth.tres");
        assert_eq!(removed, 3);
        assert_eq!(inv.base[0].as_ref().unwrap().count, 7);
    }

    #[test]
    fn destroy_at_base_zero_count_removes_whole_stack() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 10).unwrap();
        let (_, removed) = inv.destroy_at("base", 0, 0).expect("remove whole");
        assert_eq!(removed, 10);
        assert!(inv.base[0].is_none());
    }

    #[test]
    fn destroy_at_base_count_exceeds_stack_removes_all() {
        let mut inv = PlayerInventory::new();
        inv.add_item("res://items/cloth.tres", 5).unwrap();
        let (_, removed) = inv.destroy_at("base", 0, 99).expect("remove over-cap");
        assert_eq!(removed, 5, "removal caps at the stack size");
        assert!(inv.base[0].is_none());
    }

    #[test]
    fn destroy_at_base_empty_slot_errors() {
        let mut inv = PlayerInventory::new();
        assert!(inv.destroy_at("base", 0, 1).is_err());
    }

    #[test]
    fn from_rows_handles_base_and_equip_skips_bag() {
        let rows = vec![
            InventoryRow {
                location: "base".into(),
                slot: 0,
                item_path: "res://items/cloth.tres".into(),
                count: 5,
            },
            InventoryRow {
                location: "bag_3".into(),
                slot: 0,
                item_path: "res://items/iron.tres".into(),
                count: 2,
            },
            InventoryRow {
                location: "equip".into(),
                slot: 4,
                item_path: "res://items/sword.tres".into(),
                count: 1,
            },
        ];
        let inv = PlayerInventory::from_rows(&rows);
        assert_eq!(inv.total_count_of("res://items/cloth.tres"), 5);
        assert_eq!(
            inv.total_count_of("res://items/iron.tres"),
            0,
            "bag_* still skipped"
        );
        assert_eq!(
            inv.equipment.get(&4).map(|e| e.item_path.as_str()),
            Some("res://items/sword.tres"),
            "Track 13.3 honours 'equip' rows"
        );
    }

    // Track 14.1 — these tests use real registered paths so the new
    // item-vs-slot validation accepts the equip. Synthetic paths are
    // rejected by `is_equippable_in_slot` (unknown items can't go in
    // the paperdoll).
    const SWORD: &str = "res://data/loot/items/iron_short_sword.tres";
    const ROBE: &str = "res://data/loot/items/cloth_robe.tres";
    const POTION: &str = "res://data/loot/items/minor_healing_potion.tres";

    #[test]
    fn equip_moves_from_base_to_paperdoll() {
        let mut inv = PlayerInventory::new();
        inv.add_item(SWORD, 1).unwrap();
        let touched = inv.equip_from_location("base", 0, 0).expect("equip");
        assert_eq!(
            touched,
            vec![("base".to_string(), 0u32), ("equip".to_string(), 0u32)]
        );
        assert!(inv.base[0].is_none());
        assert_eq!(inv.equipment.get(&0).unwrap().item_path, SWORD);
    }

    #[test]
    fn equip_swaps_with_existing_equipped() {
        let mut inv = PlayerInventory::new();
        inv.equipment.insert(
            0,
            InventoryEntry {
                item_path: "res://data/loot/items/iron_dagger.tres".into(),
                count: 1,
            },
        );
        inv.add_item(SWORD, 1).unwrap();
        inv.equip_from_location("base", 0, 0).expect("equip-swap");
        assert_eq!(inv.equipment.get(&0).unwrap().item_path, SWORD);
        assert_eq!(
            inv.base[0].as_ref().unwrap().item_path,
            "res://data/loot/items/iron_dagger.tres",
            "old item returns to src slot"
        );
    }

    #[test]
    fn equip_rejects_empty_source() {
        let mut inv = PlayerInventory::new();
        let err = inv.equip_from_location("base", 0, 0);
        assert!(err.is_err());
    }

    #[test]
    fn equip_rejects_out_of_range_slots() {
        let mut inv = PlayerInventory::new();
        inv.add_item(SWORD, 1).unwrap();
        assert!(inv
            .equip_from_location("base", 0, EQUIP_SLOT_COUNT)
            .is_err());
        assert!(inv
            .equip_from_location("base", BASE_SLOT_COUNT as u32, 0)
            .is_err());
    }

    #[test]
    fn equip_rejects_wrong_slot_type() {
        // Cloth robe (chest, slot 3) into weapon slot (0) must reject
        // without mutating either slot.
        let mut inv = PlayerInventory::new();
        inv.add_item(ROBE, 1).unwrap();
        let err = inv.equip_from_location("base", 0, 0);
        assert!(err.is_err(), "robe into weapon slot must reject");
        assert_eq!(
            inv.base[0].as_ref().unwrap().item_path,
            ROBE,
            "source unchanged on reject"
        );
        assert!(
            !inv.equipment.contains_key(&0),
            "paperdoll unchanged on reject"
        );
    }

    #[test]
    fn equip_rejects_consumable_in_any_slot() {
        // Health potions can't be equipped anywhere.
        let mut inv = PlayerInventory::new();
        inv.add_item(POTION, 1).unwrap();
        for slot in 0..EQUIP_SLOT_COUNT {
            assert!(inv.equip_from_location("base", 0, slot).is_err());
        }
        assert_eq!(inv.base[0].as_ref().unwrap().item_path, POTION);
    }

    #[test]
    fn equip_rejects_unknown_item_path() {
        // Track 14.1 hardening — items not in the registry can't be
        // equipped. Closes the door on a client claiming a fake item
        // path is a valid weapon.
        let mut inv = PlayerInventory::new();
        inv.base[0] = Some(InventoryEntry {
            item_path: "res://items/forged_lies.tres".into(),
            count: 1,
        });
        assert!(inv.equip_from_location("base", 0, 0).is_err());
    }

    #[test]
    fn can_accept_matches_add_item_placement() {
        // Quest turn-in pre-flight (PD_W0024 slice B). SWORD stacks at 1, so
        // each needs its own empty base slot; POTION stacks at 10.
        let mut inv = PlayerInventory::new();
        // 8 empty slots — one unique item fits, and 8 distinct ones fit.
        assert!(inv.can_accept(&[(SWORD.to_string(), 1)]));
        // Fill 7 slots with distinct occupied items; 1 free slot remains.
        for i in 0..7 {
            inv.base[i] = Some(InventoryEntry {
                item_path: format!("res://data/loot/items/filler_{i}.tres"),
                count: 1,
            });
        }
        assert!(
            inv.can_accept(&[(SWORD.to_string(), 1)]),
            "1 free slot fits 1 item"
        );
        // Two distinct non-stacking items need two slots -> only one free.
        assert!(
            !inv.can_accept(&[(SWORD.to_string(), 1), (ROBE.to_string(), 1)]),
            "two items, one free slot -> rejected"
        );
        // A stackable partial fits in the last empty slot up to its cap.
        assert!(inv.can_accept(&[(POTION.to_string(), 10)]));
        assert!(
            !inv.can_accept(&[(POTION.to_string(), 11)]),
            "11 > one slot of cap 10"
        );
        // Fill the last slot -> nothing fits.
        inv.base[7] = Some(InventoryEntry {
            item_path: "res://data/loot/items/filler_7.tres".to_string(),
            count: 1,
        });
        assert!(!inv.can_accept(&[(SWORD.to_string(), 1)]), "no free slot");
        // Pre-check agrees with the real placement: what can_accept passes,
        // add_item_locating places with zero leftover, and vice versa.
        let mut inv2 = PlayerInventory::new();
        assert!(inv2.can_accept(&[(POTION.to_string(), 25)]));
        let (_t, leftover) = inv2.add_item_locating(POTION, 25).unwrap();
        assert_eq!(leftover, 0);
    }

    #[test]
    fn add_item_caps_at_max_stack_and_spills() {
        // Minor healing potion has stack_size=10. Adding 15 should
        // fill slot 0 to 10, slot 1 to 5.
        let mut inv = PlayerInventory::new();
        let (touched, leftover) = inv.add_item_locating(POTION, 15).expect("add 15 potions");
        assert_eq!(leftover, 0);
        assert_eq!(
            touched,
            vec![("base".to_string(), 0u32), ("base".to_string(), 1u32)]
        );
        assert_eq!(inv.base[0].as_ref().unwrap().count, 10);
        assert_eq!(inv.base[1].as_ref().unwrap().count, 5);
    }

    #[test]
    fn add_item_returns_leftover_when_inventory_caps_out() {
        // Fill 8 slots with 10 potions each = 80 total at cap.
        // Adding 5 more should land 0, leftover 5.
        let mut inv = PlayerInventory::new();
        let (touched, leftover) = inv.add_item_locating(POTION, 80).unwrap();
        assert_eq!(leftover, 0);
        assert_eq!(touched.len(), 8);
        let (touched2, leftover2) = inv.add_item_locating(POTION, 5).unwrap();
        assert_eq!(leftover2, 5, "no slot can accept more potions");
        assert!(touched2.is_empty(), "no slots touched on full reject");
    }

    // Track 14.2 — recompute helper tests. Build a minimal
    // PerConnection via from_spawn + a synthetic CharacterSpawn so
    // we can exercise the stat math against the real registry.
    fn make_conn() -> crate::world::connection::PerConnection {
        use crate::db::CharacterSpawn;
        use std::time::Instant;
        let spawn = CharacterSpawn {
            hunger: 14400.0,
            thirst: 14400.0,
            alignment: None,
            factions: Vec::new(),
            char_id: 1,
            account_id: 1,
            name: "Test".into(),
            race: "Human".into(),
            class: "Warrior".into(),
            level: 1,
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
            coins: protocol::world::Coins::ZERO,
            bank_coins: protocol::world::Coins::ZERO,
            zone: None,
            pos: (0.0, 0.0, 0.0),
            yaw: 0.0,
            completed_quests: Vec::new(),
            active_quests: Vec::new(),
            bind: None,
        };
        crate::world::connection::PerConnection::from_spawn(spawn, Instant::now())
    }

    #[test]
    fn recompute_no_equipment_is_noop() {
        let mut conn = make_conn();
        let r = recompute_equipped_stats(&mut conn);
        assert!(!r.any_resource_max_changed());
        assert_eq!(conn.max_hp, 100.0);
        assert_eq!(conn.equipped_armor, 0);
        assert_eq!(conn.strength, 10);
    }

    #[test]
    fn recompute_picks_up_chest_armor_and_stats() {
        // Iron Chain Vest: armor=18, str_bonus=1, con_bonus=2,
        // max_hp_bonus=25.0 (see items.toml).
        let mut conn = make_conn();
        conn.inventory.equipment.insert(
            3,
            InventoryEntry {
                item_path: "res://data/loot/items/iron_chain_vest.tres".into(),
                count: 1,
            },
        );
        let r = recompute_equipped_stats(&mut conn);
        assert_eq!(conn.equipped_armor, 18);
        assert_eq!(conn.strength, 11, "+1 str from vest");
        assert_eq!(conn.constitution, 12, "+2 con from vest");
        assert_eq!(conn.max_hp, 125.0, "+25 max_hp from vest");
        assert!(r.max_hp_changed);
        // Current HP should NOT bump on equip — mirrors GDScript's
        // apply_item_bonuses which only touches max_*.
        assert_eq!(conn.hp, 100.0);
    }

    #[test]
    fn recompute_unequip_reverses_stats_and_clamps_current_hp() {
        let mut conn = make_conn();
        // First: equip the vest.
        conn.inventory.equipment.insert(
            3,
            InventoryEntry {
                item_path: "res://data/loot/items/iron_chain_vest.tres".into(),
                count: 1,
            },
        );
        recompute_equipped_stats(&mut conn);
        // Simulate the player healing into the bonus headroom.
        conn.hp = 125.0;
        assert_eq!(conn.max_hp, 125.0);
        // Now: unequip — empty the paperdoll slot.
        conn.inventory.equipment.remove(&3);
        let r = recompute_equipped_stats(&mut conn);
        assert_eq!(conn.max_hp, 100.0, "max_hp returns to base");
        assert_eq!(conn.hp, 100.0, "current hp clamped down to new max");
        assert_eq!(conn.equipped_armor, 0);
        assert_eq!(conn.strength, 10, "str back to base");
        assert_eq!(conn.constitution, 10, "con back to base");
        assert!(r.max_hp_changed);
    }

    #[test]
    fn recompute_unequip_below_current_does_not_drop_hp() {
        // Player wears vest (max 125), is at hp 80. Unequip drops
        // max to 100; current 80 < 100 so it stays put.
        let mut conn = make_conn();
        conn.inventory.equipment.insert(
            3,
            InventoryEntry {
                item_path: "res://data/loot/items/iron_chain_vest.tres".into(),
                count: 1,
            },
        );
        recompute_equipped_stats(&mut conn);
        conn.hp = 80.0;
        conn.inventory.equipment.remove(&3);
        recompute_equipped_stats(&mut conn);
        assert_eq!(conn.hp, 80.0, "hp unchanged when below new max");
        assert_eq!(conn.max_hp, 100.0);
    }

    #[test]
    fn recompute_sums_across_multiple_pieces() {
        // Vest (chest) + iron short sword (weapon) + cloth robe — wait,
        // can't have two chests. Use vest + sword.
        // Iron Short Sword: str_bonus=2 (per items.toml).
        let mut conn = make_conn();
        conn.inventory.equipment.insert(
            0,
            InventoryEntry {
                item_path: "res://data/loot/items/iron_short_sword.tres".into(),
                count: 1,
            },
        );
        conn.inventory.equipment.insert(
            3,
            InventoryEntry {
                item_path: "res://data/loot/items/iron_chain_vest.tres".into(),
                count: 1,
            },
        );
        recompute_equipped_stats(&mut conn);
        // STR: base 10 + vest 1 + sword 2 = 13.
        assert_eq!(conn.strength, 13);
        // Armor: only the vest contributes (sword has no armor field).
        assert_eq!(conn.equipped_armor, 18);
    }

    #[test]
    fn recompute_ignores_unknown_item_paths() {
        // An item path that isn't in the registry contributes
        // nothing (and doesn't blow up). Equipment that survived
        // a registry rename without re-export effectively becomes
        // a no-op until the path is re-added.
        let mut conn = make_conn();
        conn.inventory.equipment.insert(
            3,
            InventoryEntry {
                item_path: "res://nonexistent_chest.tres".into(),
                count: 1,
            },
        );
        let r = recompute_equipped_stats(&mut conn);
        assert!(!r.any_resource_max_changed());
        assert_eq!(conn.max_hp, 100.0);
        assert_eq!(conn.equipped_armor, 0);
    }

    #[test]
    fn recompute_orthogonal_to_external_max_hp_changes() {
        // Simulate a Bless buff adding +30 max_hp via the buffs
        // pathway (touches conn.max_hp directly without changing
        // equip_stat_bonuses). A subsequent equip recompute should
        // preserve the bless contribution and only add the gear
        // delta on top — and a later unequip should leave the
        // bless contribution intact.
        let mut conn = make_conn();
        conn.max_hp += 30.0; // bless applied externally.
        assert_eq!(conn.max_hp, 130.0);
        // Equip vest: +25 max_hp from gear, total should be 155.
        conn.inventory.equipment.insert(
            3,
            InventoryEntry {
                item_path: "res://data/loot/items/iron_chain_vest.tres".into(),
                count: 1,
            },
        );
        recompute_equipped_stats(&mut conn);
        assert_eq!(conn.max_hp, 155.0, "bless 30 + gear 25 on top of base 100");
        // Unequip vest: should drop by 25, back to 130 (bless intact).
        conn.inventory.equipment.remove(&3);
        recompute_equipped_stats(&mut conn);
        assert_eq!(conn.max_hp, 130.0, "gear undone; bless preserved");
    }

    #[test]
    fn add_item_partial_fill_returns_leftover() {
        // 7 stacks of 10 potions + slot 7 holds a sword. Adding 25
        // more potions should top up nothing, fail to claim slot 7
        // (occupied by sword), leave 25 - 10 = 15 leftover? Actually
        // no: pass 1 finds no same-item slot under cap (slots 0..7
        // are all at 10), pass 2 finds slot 7 occupied, no empties
        // → all 25 are leftover, 0 touched.
        let mut inv = PlayerInventory::new();
        for i in 0..7 {
            inv.base[i] = Some(InventoryEntry {
                item_path: POTION.into(),
                count: 10,
            });
        }
        inv.base[7] = Some(InventoryEntry {
            item_path: SWORD.into(),
            count: 1,
        });
        let (touched, leftover) = inv.add_item_locating(POTION, 25).unwrap();
        assert!(touched.is_empty());
        assert_eq!(leftover, 25);
    }

    #[test]
    fn unequip_moves_to_base() {
        let mut inv = PlayerInventory::new();
        inv.equipment.insert(
            0,
            InventoryEntry {
                item_path: "res://items/sword.tres".into(),
                count: 1,
            },
        );
        let touched = inv.unequip_to_base(0, 3).expect("unequip");
        assert_eq!(touched, vec![("base", 3u32), ("equip", 0u32)]);
        assert!(!inv.equipment.contains_key(&0));
        assert_eq!(
            inv.base[3].as_ref().unwrap().item_path,
            "res://items/sword.tres"
        );
    }

    #[test]
    fn unequip_swaps_with_existing_base_slot() {
        // Both items must be equippable in the target slot for the
        // swap to land; Track 14.3 added the dst-equippable check.
        let mut inv = PlayerInventory::new();
        inv.equipment.insert(
            0,
            InventoryEntry {
                item_path: SWORD.into(),
                count: 1,
            },
        );
        inv.add_item("res://data/loot/items/iron_dagger.tres", 1)
            .unwrap();
        inv.unequip_to_base(0, 0).expect("unequip-swap");
        assert_eq!(inv.base[0].as_ref().unwrap().item_path, SWORD);
        assert_eq!(
            inv.equipment.get(&0).unwrap().item_path,
            "res://data/loot/items/iron_dagger.tres"
        );
    }

    #[test]
    fn unequip_rejects_swap_into_nonequippable_base() {
        // Potion can't be equipped, so unequip-into-base-with-potion
        // must reject without mutating either slot.
        let mut inv = PlayerInventory::new();
        inv.equipment.insert(
            0,
            InventoryEntry {
                item_path: SWORD.into(),
                count: 1,
            },
        );
        inv.add_item(POTION, 1).unwrap();
        let err = inv.unequip_to_base(0, 0);
        assert!(err.is_err());
        assert_eq!(
            inv.equipment.get(&0).unwrap().item_path,
            SWORD,
            "equip unchanged on reject"
        );
        assert_eq!(
            inv.base[0].as_ref().unwrap().item_path,
            POTION,
            "base unchanged on reject"
        );
    }

    #[test]
    fn unequip_rejects_empty_paperdoll_slot() {
        let mut inv = PlayerInventory::new();
        let err = inv.unequip_to_base(0, 0);
        assert!(err.is_err());
    }

    // Track 14.3 — bag location tests.
    const POUCH: &str = "res://data/loot/items/small_pouch.tres";

    #[test]
    fn ensure_bag_init_allocates_inner_vec_for_bag() {
        let mut inv = PlayerInventory::new();
        inv.base[3] = Some(InventoryEntry {
            item_path: POUCH.into(),
            count: 1,
        });
        inv.ensure_bag_init(3);
        let arr = inv.bags.get(&3u8).expect("bag init");
        assert_eq!(arr.len(), 4, "small_pouch has bag_num_slots=4");
        assert!(arr.iter().all(|s| s.is_none()));
    }

    #[test]
    fn ensure_bag_init_clears_when_base_no_longer_bag() {
        let mut inv = PlayerInventory::new();
        inv.base[3] = Some(InventoryEntry {
            item_path: POUCH.into(),
            count: 1,
        });
        inv.ensure_bag_init(3);
        assert!(inv.bags.contains_key(&3u8));
        inv.base[3] = Some(InventoryEntry {
            item_path: SWORD.into(),
            count: 1,
        });
        inv.ensure_bag_init(3);
        assert!(!inv.bags.contains_key(&3u8));
    }

    #[test]
    fn splitting_a_bag_never_loses_what_it_holds() {
        let mut inv = PlayerInventory::new();
        inv.base[0] = Some(InventoryEntry {
            item_path: POUCH.into(),
            count: 1,
        });
        inv.ensure_bag_init(0);
        inv.bags.get_mut(&0u8).expect("bag init")[2] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 3,
        });
        let before = inv.all_stacks();
        assert_eq!(inv.split_base(0, 1, 1), Err(MoveError::BagNotEmpty));
        assert_eq!(inv.all_stacks(), before, "a refused split moves nothing");
        assert!(inv.base[1].is_none());
        // Empty, there is nothing to lose: it goes across whole.
        inv.bags.get_mut(&0u8).expect("bag")[2] = None;
        inv.split_base(0, 1, 1).expect("an empty bag splits across");
        assert!(inv.base[0].is_none() && !inv.bags.contains_key(&0u8));
        assert_eq!(inv.bags.get(&1u8).expect("its slots came along").len(), 4);
    }

    #[test]
    fn add_item_locating_initialises_bag_on_loot_grant() {
        let mut inv = PlayerInventory::new();
        let (touched, leftover) = inv.add_item_locating(POUCH, 1).unwrap();
        assert_eq!(leftover, 0);
        assert_eq!(touched, vec![("base".to_string(), 0u32)]);
        assert!(
            inv.bags.contains_key(&0u8),
            "looted bag must allocate its inner Vec"
        );
    }

    #[test]
    fn move_bag_swaps_inner_slots() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        let bag = inv.bags.get_mut(&0u8).unwrap();
        bag[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 3,
        });
        bag[2] = Some(InventoryEntry {
            item_path: SWORD.into(),
            count: 1,
        });
        let touched = inv.move_bag(0, 0, 2).expect("swap");
        assert_eq!(touched.len(), 2);
        let bag = inv.bags.get(&0u8).unwrap();
        assert_eq!(bag[0].as_ref().unwrap().item_path, SWORD);
        assert_eq!(bag[2].as_ref().unwrap().item_path, POTION);
    }

    #[test]
    fn move_across_bag_to_bag_merges_swaps_and_refuses_in_place() {
        let entry = |path: &str, count| {
            Some(InventoryEntry {
                item_path: path.into(),
                count,
            })
        };
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[0] = entry(BREAD, 15);
        inv.bags.get_mut(&1u8).unwrap()[0] = entry(BREAD, 10);
        inv.bags.get_mut(&1u8).unwrap()[1] = entry(SWORD, 1);
        // A merge fills to the stack cap (20); the rest stays where it was.
        inv.move_across("bag_0", 0, "bag_1", 0).expect("merge");
        assert_eq!(inv.bags[&1u8][0], entry(BREAD, 20));
        assert_eq!(inv.bags[&0u8][0], entry(BREAD, 5));
        // A different item swaps across the two bags.
        inv.move_across("bag_0", 0, "bag_1", 1).expect("swap");
        assert_eq!(inv.bags[&0u8][0], entry(SWORD, 1));
        assert_eq!(inv.bags[&1u8][1], entry(BREAD, 5));
        // Refusals move nothing.
        let (base, bags) = (inv.base.clone(), inv.bags.clone());
        assert_eq!(
            inv.move_across("bag_0", 3, "bag_1", 2),
            Err(MoveError::SourceEmpty)
        );
        assert_eq!(
            inv.move_across("bag_0", 0, "bag_5", 0),
            Err(MoveError::NoDestinationBag)
        );
        assert_eq!(
            inv.move_across("bag_0", 0, "bag_1", 99),
            Err(MoveError::DestinationBagSlotOutOfRange)
        );
        assert_eq!(inv.base, base);
        assert_eq!(inv.bags, bags);
    }

    #[test]
    fn equip_from_a_bag_puts_the_worn_piece_back_in_its_slot() {
        let dagger = "res://data/loot/items/iron_dagger.tres";
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[2] = Some(InventoryEntry {
            item_path: SWORD.into(),
            count: 1,
        });
        inv.equipment.insert(
            0,
            InventoryEntry {
                item_path: dagger.into(),
                count: 1,
            },
        );
        // An empty source is refused before anything moves.
        let bags = inv.bags.clone();
        assert_eq!(
            inv.equip_from_location("bag_0", 3, 0),
            Err(MoveError::SourceEmpty)
        );
        assert_eq!(inv.bags, bags);
        assert_eq!(inv.equipment[&0].item_path, dagger);
        inv.equip_from_location("bag_0", 2, 0)
            .expect("equip from the bag");
        assert_eq!(inv.equipment[&0].item_path, SWORD);
        assert_eq!(
            inv.bags[&0u8][2].as_ref().map(|e| e.item_path.as_str()),
            Some(dagger),
            "the dagger takes the sword's place in the bag"
        );
    }

    #[test]
    fn move_base_moves_a_full_bag_with_its_contents() {
        // Full-bags-move (2026-09-17 scope): the contents Vec follows the
        // bag to its destination and the deltas name both keys' inners.
        let mut inv = PlayerInventory::new();
        inv.base[0] = Some(InventoryEntry {
            item_path: POUCH.into(),
            count: 1,
        });
        inv.ensure_bag_init(0);
        inv.bags.get_mut(&0u8).unwrap()[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 2,
        });
        let touched = inv.move_base(0, 4).expect("full bag moves now");
        assert!(inv.base[0].is_none(), "source vacated");
        assert_eq!(inv.base[4].as_ref().unwrap().item_path, POUCH);
        assert!(!inv.bags.contains_key(&0u8), "old key gone");
        let arr = inv.bags.get(&4u8).expect("contents re-keyed to dst");
        assert_eq!(arr[0].as_ref().unwrap().item_path, POTION);
        assert_eq!(arr[0].as_ref().unwrap().count, 2);
        assert!(
            touched.contains(&("bag_0".to_string(), 0)),
            "old inner cleared"
        );
        assert!(
            touched.contains(&("bag_4".to_string(), 0)),
            "new inner fanned"
        );
    }

    #[test]
    fn move_base_swaps_two_full_bags_contents_intact() {
        let mut inv = PlayerInventory::new();
        for (idx, inner) in [(0usize, POTION), (4usize, BREAD)] {
            inv.base[idx] = Some(InventoryEntry {
                item_path: POUCH.into(),
                count: 1,
            });
            inv.ensure_bag_init(idx);
            inv.bags.get_mut(&(idx as u8)).unwrap()[0] = Some(InventoryEntry {
                item_path: inner.into(),
                count: 1,
            });
        }
        // Same item_path on both sides — bags never merge, so this swaps.
        inv.move_base(0, 4).expect("two full bags swap");
        assert_eq!(
            inv.bags.get(&0u8).unwrap()[0].as_ref().unwrap().item_path,
            BREAD
        );
        assert_eq!(
            inv.bags.get(&4u8).unwrap()[0].as_ref().unwrap().item_path,
            POTION
        );
        assert_eq!(inv.base[0].as_ref().unwrap().count, 1, "no phantom merge");
        assert_eq!(inv.base[4].as_ref().unwrap().count, 1);
    }

    #[test]
    fn move_base_allows_empty_bag() {
        let mut inv = PlayerInventory::new();
        inv.base[0] = Some(InventoryEntry {
            item_path: POUCH.into(),
            count: 1,
        });
        inv.ensure_bag_init(0);
        inv.move_base(0, 4).expect("empty bag moves");
        assert_eq!(inv.base[4].as_ref().unwrap().item_path, POUCH);
        assert!(inv.base[0].is_none());
        assert!(
            inv.bags.contains_key(&4u8),
            "bag entry follows the bag to its new slot"
        );
        assert!(
            !inv.bags.contains_key(&0u8),
            "bag entry leaves the old slot"
        );
    }

    const BREAD: &str = "res://data/loot/items/bread_loaf.tres"; // stack_size 20

    /// Dragging one stack onto another must not build a stack larger than the
    /// item allows. A 2026-08-20 playtest log caught a 41-stack of bread whose
    /// limit was 10, built by hand-merging: the move paths merged with a bare
    /// `saturating_add` and never consulted `items::max_stack`.
    #[test]
    fn move_merge_caps_at_stack_size_and_leaves_the_remainder() {
        let mut inv = PlayerInventory::new();
        inv.base[0] = Some(InventoryEntry {
            item_path: BREAD.into(),
            count: 15,
        });
        inv.base[1] = Some(InventoryEntry {
            item_path: BREAD.into(),
            count: 15,
        });

        inv.move_across("base", 0, "base", 1).expect("merge");

        // 15 + 15 = 30, but the cap is 20: dst fills, src keeps the rest.
        assert_eq!(
            inv.base[1].as_ref().map(|e| e.count),
            Some(20),
            "destination must stop at the item's stack size"
        );
        assert_eq!(
            inv.base[0].as_ref().map(|e| e.count),
            Some(10),
            "the overflow must stay in the source slot, not vanish"
        );

        // Nothing invented, nothing destroyed.
        let total: u32 = inv.base.iter().flatten().map(|e| e.count).sum();
        assert_eq!(total, 30, "total count must be conserved");
    }

    /// A merge that fits entirely still empties the source, as before.
    #[test]
    fn move_merge_under_the_cap_still_moves_the_whole_stack() {
        let mut inv = PlayerInventory::new();
        inv.base[0] = Some(InventoryEntry {
            item_path: BREAD.into(),
            count: 5,
        });
        inv.base[1] = Some(InventoryEntry {
            item_path: BREAD.into(),
            count: 5,
        });

        inv.move_across("base", 0, "base", 1).expect("merge");

        assert_eq!(inv.base[1].as_ref().map(|e| e.count), Some(10));
        assert!(
            inv.base[0].is_none(),
            "source must be empty when everything fit"
        );
    }

    /// The split path names an explicit count, so it rejects rather than
    /// silently moving fewer than asked.
    #[test]
    fn split_rejects_when_it_would_exceed_the_stack_size() {
        let mut inv = PlayerInventory::new();
        inv.base[0] = Some(InventoryEntry {
            item_path: BREAD.into(),
            count: 20,
        });
        inv.base[1] = Some(InventoryEntry {
            item_path: BREAD.into(),
            count: 18,
        });

        let err = inv.split_base(0, 1, 10);
        assert!(err.is_err(), "18 + 10 exceeds the cap of 20, so reject");
        assert_eq!(
            inv.base[0].as_ref().map(|e| e.count),
            Some(20),
            "a rejected split must not mutate the source"
        );
        assert_eq!(
            inv.base[1].as_ref().map(|e| e.count),
            Some(18),
            "a rejected split must not mutate the destination"
        );
    }

    #[test]
    fn move_across_base_to_bag_rejects_bag_in_bag() {
        // Putting a bag-typed item inside another bag's inner slot
        // must reject — no bag-in-bag.
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap(); // base[0] = pouch
        inv.base[1] = Some(InventoryEntry {
            item_path: POUCH.into(),
            count: 1,
        });
        inv.ensure_bag_init(1);
        // Source: base[1] = a (different) pouch. Dst: bag at base 0,
        // inner slot 2.
        let err = inv.move_across("base", 1, "bag_0", 2);
        assert!(err.is_err());
    }

    #[test]
    fn move_across_base_to_bag_transfers_item() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap(); // base[0] = pouch
        inv.base[1] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 5,
        });
        let touched = inv.move_across("base", 1, "bag_0", 2).expect("transfer");
        assert_eq!(touched.len(), 2);
        assert!(inv.base[1].is_none(), "source cleared");
        assert_eq!(
            inv.bags.get(&0u8).unwrap()[2].as_ref().unwrap().item_path,
            POTION
        );
    }

    // ── 2026-09-09: grants spill into bags ──

    #[test]
    fn grant_spills_into_bag_inners_when_base_is_full() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap(); // base[0] = pouch
        for i in 1..BASE_SLOT_COUNT {
            inv.base[i] = Some(InventoryEntry {
                item_path: SWORD.into(),
                count: 1,
            });
        }
        let (touched, leftover) = inv.add_item_locating(POTION, 5).unwrap();
        assert_eq!(leftover, 0, "the pouch had room");
        assert_eq!(touched, vec![("bag_0".to_string(), 0u32)]);
        assert_eq!(inv.bags.get(&0u8).unwrap()[0].as_ref().unwrap().count, 5);
    }

    #[test]
    fn grant_tops_up_a_bag_stack_before_claiming_base_empties() {
        // Pass order: base top-ups, bag top-ups, base empties, bag
        // empties. With 5 potions already in the pouch (cap 10) and base
        // slots free, granting 7 fills the bag stack to 10 first and only
        // then claims a base slot for the remaining 2.
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 5,
        });
        let (touched, leftover) = inv.add_item_locating(POTION, 7).unwrap();
        assert_eq!(leftover, 0);
        assert_eq!(
            touched,
            vec![("bag_0".to_string(), 0u32), ("base".to_string(), 1u32)]
        );
        assert_eq!(inv.bags.get(&0u8).unwrap()[0].as_ref().unwrap().count, 10);
        assert_eq!(inv.base[1].as_ref().unwrap().count, 2);
    }

    #[test]
    fn a_granted_bag_never_lands_inside_a_bag() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap(); // base[0] = pouch, inners empty
        for i in 1..BASE_SLOT_COUNT {
            inv.base[i] = Some(InventoryEntry {
                item_path: SWORD.into(),
                count: 1,
            });
        }
        let (touched, leftover) = inv.add_item_locating(POUCH, 1).unwrap();
        assert!(
            touched.is_empty(),
            "bag-in-bag stays banned on the grant path"
        );
        assert_eq!(leftover, 1);
    }

    #[test]
    fn can_accept_counts_bag_space_because_it_probes_the_real_placer() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        for i in 1..BASE_SLOT_COUNT {
            inv.base[i] = Some(InventoryEntry {
                item_path: SWORD.into(),
                count: 1,
            });
        }
        assert!(
            inv.can_accept(&[(POTION.to_string(), 5)]),
            "pouch space counts"
        );
        assert!(
            !inv.can_accept(&[(POUCH.to_string(), 1)]),
            "a bag can only go to base, and base is full"
        );
        // The probe must not mutate the real inventory.
        assert!(inv.bags.get(&0u8).unwrap()[0].is_none());
    }

    // ── PD_W0027: the cursor slot ──

    #[test]
    fn cursor_lift_and_place_roundtrip() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap(); // base[0] = pouch
        inv.base[1] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 5,
        });
        let touched = inv.move_across("base", 1, "cursor", 0).expect("lift");
        assert_eq!(touched.len(), 2);
        assert!(inv.base[1].is_none(), "source cleared");
        assert_eq!(inv.cursor.as_ref().unwrap().item_path, POTION);
        let touched = inv.move_across("cursor", 0, "bag_0", 2).expect("place");
        assert_eq!(touched.len(), 2);
        assert!(inv.cursor.is_none(), "cursor cleared after place");
        assert_eq!(inv.bags.get(&0u8).unwrap()[2].as_ref().unwrap().count, 5);
    }

    #[test]
    fn cursor_lift_merges_capped_leftover_stays_in_slot() {
        // POTION stacks to 10. Cursor holds 6; lifting 7 more tops the
        // cursor at 10 and leaves 3 behind — never a silent overcap.
        let mut inv = PlayerInventory::new();
        inv.cursor = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 6,
        });
        inv.base[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 7,
        });
        inv.move_across("base", 0, "cursor", 0).expect("merge lift");
        assert_eq!(inv.cursor.as_ref().unwrap().count, 10);
        assert_eq!(inv.base[0].as_ref().unwrap().count, 3);
    }

    #[test]
    fn cursor_place_swaps_different_item_into_hand() {
        let mut inv = PlayerInventory::new();
        inv.cursor = Some(InventoryEntry {
            item_path: SWORD.into(),
            count: 1,
        });
        inv.base[3] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 4,
        });
        inv.move_across("cursor", 0, "base", 3).expect("swap place");
        assert_eq!(inv.base[3].as_ref().unwrap().item_path, SWORD);
        assert_eq!(inv.cursor.as_ref().unwrap().item_path, POTION);
        assert_eq!(inv.cursor.as_ref().unwrap().count, 4);
    }

    #[test]
    fn cursor_lifts_a_nonempty_bag_and_places_it_back() {
        // Full-bags-move: lifting re-keys contents to CURSOR_BAG_KEY, the
        // placer never fills a held bag, and placing re-keys them back.
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 1,
        });
        inv.move_across("base", 0, "cursor", 0)
            .expect("full bag lifts now");
        assert_eq!(inv.cursor.as_ref().unwrap().item_path, POUCH);
        assert!(!inv.bags.contains_key(&0u8), "old key gone while held");
        assert_eq!(
            inv.bags.get(&CURSOR_BAG_KEY).unwrap()[0]
                .as_ref()
                .unwrap()
                .item_path,
            POTION,
            "contents ride the cursor"
        );
        // Nothing lands inside the held bag: fill base, then grant more.
        for i in 0..BASE_SLOT_COUNT {
            if inv.base[i].is_none() {
                inv.base[i] = Some(InventoryEntry {
                    item_path: SWORD.into(),
                    count: 1,
                });
            }
        }
        let (placed, leftover) = inv.add_item_locating(POTION, 1).unwrap();
        assert!(placed.is_empty(), "held bag must not receive grants");
        assert_eq!(leftover, 1);
        // Held-bag inners are not addressable from the wire.
        assert_eq!(
            inv.move_across(&format!("bag_{CURSOR_BAG_KEY}"), 0, "base", 1)
                .unwrap_err(),
            MoveError::BagInHand
        );
        // Destroy/drop of the held non-empty bag refuses (contents would
        // orphan or strand).
        assert_eq!(
            inv.destroy_at("cursor", 0, 0).unwrap_err(),
            MoveError::BagNotEmpty
        );
        // Place it back down (swap with the sword now in base 0).
        inv.move_across("cursor", 0, "base", 0)
            .expect("swap-place the full bag");
        assert_eq!(inv.base[0].as_ref().unwrap().item_path, POUCH);
        assert_eq!(inv.cursor.as_ref().unwrap().item_path, SWORD);
        assert!(
            !inv.bags.contains_key(&CURSOR_BAG_KEY),
            "cursor key vacated"
        );
        assert_eq!(
            inv.bags.get(&0u8).unwrap()[0].as_ref().unwrap().item_path,
            POTION,
            "contents re-keyed home"
        );
    }

    #[test]
    fn death_strips_a_held_bag_and_its_contents() {
        // The plan's death-path requirement: a cursor holding a non-empty
        // bag strips bag AND contents to the corpse.
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 3,
        });
        inv.move_across("base", 0, "cursor", 0)
            .expect("lift the full bag");
        let stacks = inv.all_stacks();
        assert!(
            stacks.contains(&(POUCH.to_string(), 1)),
            "bag reaches the corpse"
        );
        assert!(
            stacks.contains(&(POTION.to_string(), 3)),
            "contents reach the corpse"
        );
        inv.clear_all();
        assert!(inv.cursor.is_none());
        assert!(
            inv.bags.is_empty(),
            "no orphaned held-bag contents after death"
        );
        assert!(inv.all_stacks().is_empty());
    }

    #[test]
    fn held_bag_round_trips_through_persistence() {
        // to_rows emits bag_255 rows for a held bag's contents and
        // from_rows reconstructs them — logging out mid-hold loses nothing.
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 2,
        });
        inv.move_across("base", 0, "cursor", 0).expect("lift");
        let rows = inv.to_rows();
        let reloaded = PlayerInventory::from_rows(&rows);
        assert_eq!(reloaded.cursor.as_ref().unwrap().item_path, POUCH);
        assert_eq!(
            reloaded.bags.get(&CURSOR_BAG_KEY).unwrap()[0]
                .as_ref()
                .unwrap()
                .count,
            2,
            "held-bag contents survive the round trip"
        );
    }

    #[test]
    fn cursor_held_bag_never_enters_a_bag() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap(); // base[0] = pouch (empty)
        inv.cursor = Some(InventoryEntry {
            item_path: POUCH.into(),
            count: 1,
        });
        // Direct place into an inner slot.
        let err = inv.move_across("cursor", 0, "bag_0", 0).unwrap_err();
        assert_eq!(err, MoveError::BagInsideBag);
        // Swap variant: lifting an inner item while holding a bag
        // would push the bag into the inner slot.
        inv.bags.get_mut(&0u8).unwrap()[1] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 2,
        });
        let err = inv.move_across("bag_0", 1, "cursor", 0).unwrap_err();
        assert_eq!(err, MoveError::BagInsideBag);
    }

    #[test]
    fn cursor_survives_a_rows_roundtrip() {
        let mut inv = PlayerInventory::new();
        inv.cursor = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 8,
        });
        let rows = inv.to_rows();
        assert!(rows.iter().any(|r| r.location == "cursor" && r.count == 8));
        let back = PlayerInventory::from_rows(&rows);
        assert_eq!(back.cursor.as_ref().unwrap().item_path, POTION);
        assert_eq!(back.cursor.as_ref().unwrap().count, 8);
    }

    #[test]
    fn cursor_is_stripped_to_the_corpse_with_everything_else() {
        let mut inv = PlayerInventory::new();
        inv.cursor = Some(InventoryEntry {
            item_path: SWORD.into(),
            count: 1,
        });
        let stacks = inv.all_stacks();
        assert!(
            stacks.iter().any(|(p, c)| p == SWORD && *c == 1),
            "held item must die with you, not shelter from the penalty"
        );
    }

    #[test]
    fn clear_all_strips_the_cursor_too() {
        // The death-dupe regression (2026-08-28): the corpse takes
        // all_stacks() and the owner is then cleared — if the hand
        // survives the clear, the held item exists twice.
        let mut inv = PlayerInventory::new();
        inv.base[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 3,
        });
        inv.cursor = Some(InventoryEntry {
            item_path: SWORD.into(),
            count: 1,
        });
        inv.clear_all();
        assert!(inv.base[0].is_none());
        assert!(
            inv.cursor.is_none(),
            "a held item must die with the rest — anything less is a dupe"
        );
        assert!(inv.all_stacks().is_empty());
    }

    #[test]
    fn unequip_to_cursor_lifts_the_worn_item() {
        let mut inv = PlayerInventory::new();
        inv.equipment.insert(
            0,
            InventoryEntry {
                item_path: SWORD.into(),
                count: 1,
            },
        );
        let touched = inv.unequip_to_cursor(0).expect("lift off the doll");
        assert_eq!(touched.len(), 2);
        assert!(!inv.equipment.contains_key(&0), "slot emptied");
        assert_eq!(inv.cursor.as_ref().unwrap().item_path, SWORD);
    }

    #[test]
    fn unequip_to_cursor_refuses_a_full_hand() {
        let mut inv = PlayerInventory::new();
        inv.equipment.insert(
            0,
            InventoryEntry {
                item_path: SWORD.into(),
                count: 1,
            },
        );
        inv.cursor = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 1,
        });
        let err = inv.unequip_to_cursor(0).unwrap_err();
        assert_eq!(err, MoveError::CursorOccupied);
        assert!(inv.equipment.contains_key(&0), "nothing moved on refusal");
    }

    #[test]
    fn cursor_to_cursor_is_a_noop() {
        let mut inv = PlayerInventory::new();
        inv.cursor = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 1,
        });
        let touched = inv.move_across("cursor", 0, "cursor", 0).expect("noop");
        assert!(touched.is_empty());
        assert_eq!(inv.cursor.as_ref().unwrap().count, 1);
    }

    #[test]
    fn move_across_bag_to_base_swap_rejects_bag_dst() {
        // base[1] holds a different pouch (a bag). Trying to swap
        // a non-bag item out of bag 0 into base 1 would push the
        // bag from base 1 into bag 0's inner slot → bag-in-bag.
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap(); // base[0] = pouch
        inv.bags.get_mut(&0u8).unwrap()[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 3,
        });
        inv.base[1] = Some(InventoryEntry {
            item_path: POUCH.into(),
            count: 1,
        });
        inv.ensure_bag_init(1);
        let err = inv.move_across("bag_0", 0, "base", 1);
        assert!(err.is_err());
    }

    #[test]
    fn destroy_at_rejects_non_empty_bag() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 1,
        });
        assert!(
            inv.destroy_at("base", 0, 0).is_err(),
            "removing a non-empty bag is rejected"
        );
        assert!(
            inv.base[0].is_some(),
            "bag still in base after rejected removal"
        );
    }

    #[test]
    fn roundtrip_with_bag_contents() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[0] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 3,
        });
        inv.bags.get_mut(&0u8).unwrap()[3] = Some(InventoryEntry {
            item_path: SWORD.into(),
            count: 1,
        });
        let rows = inv.to_rows();
        // 1 base row (pouch) + 2 bag_0 rows.
        assert_eq!(rows.len(), 3, "{rows:?}");
        let restored = PlayerInventory::from_rows(&rows);
        assert_eq!(restored.base[0].as_ref().unwrap().item_path, POUCH);
        let bag = restored.bags.get(&0u8).expect("bag restored");
        assert_eq!(bag.len(), 4, "vec sized from registry's bag_num_slots");
        assert_eq!(bag[0].as_ref().unwrap().item_path, POTION);
        assert_eq!(bag[0].as_ref().unwrap().count, 3);
        assert_eq!(bag[3].as_ref().unwrap().item_path, SWORD);
        assert!(bag[1].is_none() && bag[2].is_none());
    }

    #[test]
    fn snapshot_entries_include_bag_rows() {
        let mut inv = PlayerInventory::new();
        inv.add_item_locating(POUCH, 1).unwrap();
        inv.bags.get_mut(&0u8).unwrap()[1] = Some(InventoryEntry {
            item_path: POTION.into(),
            count: 2,
        });
        let entries = inv.to_snapshot_entries();
        let has_pouch = entries
            .iter()
            .any(|(loc, slot, p, _)| loc == "base" && *slot == 0 && p == POUCH);
        let has_potion = entries
            .iter()
            .any(|(loc, slot, p, c)| loc == "bag_0" && *slot == 1 && p == POTION && *c == 2);
        assert!(has_pouch);
        assert!(has_potion);
    }

    const CAP: &str = "res://data/loot/items/cloth_cap.tres"; // head, slot 2

    /// Corpse auto-re-equip: what goes onto the corpse names the slot each
    /// worn piece was worn in, worn gear first in paperdoll order, and covers
    /// exactly the stacks `all_stacks` does (a stack missed here would survive
    /// death; one counted twice would be a dupe).
    #[test]
    fn corpse_stacks_mark_worn_gear_with_its_slot() {
        let mut inv = PlayerInventory::new();
        inv.equipment.insert(
            3,
            InventoryEntry {
                item_path: ROBE.into(),
                count: 1,
            },
        );
        inv.equipment.insert(
            2,
            InventoryEntry {
                item_path: CAP.into(),
                count: 1,
            },
        );
        inv.base[0] = Some(InventoryEntry {
            item_path: VAULT_ITEM.into(),
            count: 4,
        });
        inv.cursor = Some(InventoryEntry {
            item_path: VAULT_ITEM.into(),
            count: 1,
        });
        let stacks = inv.corpse_stacks();
        assert_eq!(
            stacks[0],
            (CAP.to_string(), 1, Some(2)),
            "worn gear first, by slot"
        );
        assert_eq!(stacks[1], (ROBE.to_string(), 1, Some(3)));
        assert!(
            stacks[2..].iter().all(|(_, _, worn)| worn.is_none()),
            "the rest was carried"
        );
        let mut flat: Vec<(String, u32)> = stacks.into_iter().map(|(p, n, _)| (p, n)).collect();
        let mut all = inv.all_stacks();
        flat.sort();
        all.sort();
        assert_eq!(
            flat, all,
            "the same stacks as all_stacks, no more and no fewer"
        );
    }

    /// Gear goes back on only where it was worn, only if that slot is empty,
    /// and only if the slot still takes it; otherwise nothing changes and the
    /// caller bags the item. It never displaces what the player wears now.
    #[test]
    fn restore_worn_puts_gear_back_only_on_an_empty_slot_that_takes_it() {
        let mut inv = PlayerInventory::new();
        assert!(
            inv.restore_worn(ROBE, 1, 3),
            "an empty chest slot takes the robe"
        );
        assert_eq!(inv.equipment.get(&3).unwrap().item_path, ROBE);
        assert!(!inv.restore_worn(ROBE, 1, 3), "an occupied slot refuses");
        assert_eq!(inv.equipment.len(), 1, "and the worn robe is untouched");
        assert!(
            !inv.restore_worn(ROBE, 1, 2),
            "a robe does not go on the head"
        );
        assert!(
            !inv.restore_worn(CAP, 1, EQUIP_SLOT_COUNT),
            "a slot past the paperdoll refuses"
        );
        assert!(!inv.restore_worn(CAP, 0, 2), "nothing to put on refuses");
        assert!(
            !inv.restore_worn("res://data/loot/items/no_such_item.tres", 1, 2),
            "an unknown item refuses"
        );
        assert!(inv.restore_worn(CAP, 1, 2));
    }
}

/// Property test: no sequence of moves creates or destroys an item. Random
/// contents (food, water, a sword, pouches holding food) and a random sequence
/// of moves between base slots, bag slots and the cursor, valid or not; after every move the count
/// of each item across the whole inventory is what it was. Moves are where a
/// dupe would hide (merges, swaps, a bag carrying its contents).
#[cfg(test)]
mod move_properties {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    const PATHS: [&str; 4] = [
        "res://data/loot/items/bread_loaf.tres",
        "res://data/loot/items/water_flask.tres",
        "res://data/loot/items/iron_short_sword.tres",
        "res://data/loot/items/small_pouch.tres",
    ];

    const BREAD: &str = PATHS[0];
    const WATER: &str = PATHS[1];
    const POUCH: &str = PATHS[3];
    const NO_DROP: &str = "res://data/loot/items/ragged_shirt.tres";
    /// What the vault property starts with: the four above, twice the pouches
    /// (bags are where a vault dupe would hide), and a NO DROP item.
    const VAULT_PATHS: [&str; 6] = [BREAD, WATER, PATHS[2], POUCH, POUCH, NO_DROP];

    fn totals(inv: &PlayerInventory) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for (path, count) in inv.all_stacks() {
            *out.entry(path).or_insert(0) += u64::from(count);
        }
        out
    }

    /// Base slots, bag slots and the cursor (the hand: lifting a full pouch
    /// onto it re-keys its contents, the path where a dupe once hid).
    fn location() -> impl Strategy<Value = (String, u32)> {
        prop_oneof![
            4 => (0u32..BASE_SLOT_COUNT as u32).prop_map(|s| ("base".to_string(), s)),
            4 => (0usize..BASE_SLOT_COUNT, 0u32..6).prop_map(|(b, s)| (format!("bag_{b}"), s)),
            1 => Just(("cursor".to_string(), 0)),
        ]
    }

    /// One step of the vault property: an inventory move, or a click on a
    /// vault cell (which vault, which cell, lift or place).
    #[derive(Debug, Clone)]
    enum Step {
        Move((String, u32), (String, u32)),
        Vault(bool, VaultCell, bool),
        /// An empty contents store left under the hand's key while the hand
        /// holds no bag: what destroying an empty held bag used to leave.
        StaleHandStore,
    }

    fn vault_cell() -> impl Strategy<Value = VaultCell> {
        prop_oneof![
            3 => (0usize..BANK_VAULT_SLOTS + 1).prop_map(VaultCell::Slot),
            2 => (0usize..BANK_VAULT_SLOTS, 0usize..5).prop_map(|(s, i)| VaultCell::Inner(s, i)),
        ]
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            1 => (location(), location()).prop_map(|(a, b)| Step::Move(a, b)),
            4 => (any::<bool>(), vault_cell(), any::<bool>())
                .prop_map(|(shared, cell, to_cursor)| Step::Vault(shared, cell, to_cursor)),
            1 => Just(Step::StaleHandStore),
        ]
    }

    /// The inventory less an EMPTY contents store under a hand that holds no
    /// bag: nothing is saved of one, so it is not a difference.
    fn without_stale_store(inv: &PlayerInventory) -> PlayerInventory {
        let mut out = inv.clone();
        if !out
            .cursor
            .as_ref()
            .is_some_and(|e| is_bag_item(&e.item_path))
            && !out.bag_key_is_nonempty(CURSOR_BAG_KEY)
        {
            out.bags.remove(&CURSOR_BAG_KEY);
        }
        out
    }

    /// A vault holds only what its rules allow: a contents Vec exactly where a
    /// bag rests, as long as the bag has slots, with no bag inside it, and
    /// nothing NO DROP in the shared vault.
    fn vault_is_sound(v: &ItemVault) -> Result<(), TestCaseError> {
        for (i, slot) in v.slots.iter().enumerate() {
            let bag_slots = slot
                .as_ref()
                .and_then(|e| items::bag_num_slots(&e.item_path));
            let contents = v.bags.get(&(i as u8));
            prop_assert_eq!(
                bag_slots.map(|n| n as usize),
                contents.map(Vec::len),
                "slot {}",
                i
            );
            for inner in contents.into_iter().flatten().flatten() {
                prop_assert!(
                    !is_bag_item(&inner.item_path),
                    "a bag inside the bag in slot {}",
                    i
                );
            }
        }
        prop_assert!(v.bags.keys().all(|k| usize::from(*k) < v.slots.len()));
        for (path, _) in v.all_stacks() {
            prop_assert!(!v.refuses(&path), "{} in a vault that refuses it", path);
        }
        Ok(())
    }

    proptest! {
        /// The vault in the cursor grammar (PD_W0032): whatever is clicked, in
        /// whatever order, between the bags, the hand and both vaults, every
        /// item that existed still exists exactly once, a refused click
        /// changes nothing, and each vault stays sound.
        #[test]
        fn vault_clicks_never_create_or_destroy_items(
            contents in proptest::collection::vec((0usize..VAULT_PATHS.len(), 1i32..15), BASE_SLOT_COUNT),
            banked in proptest::collection::vec((0usize..VAULT_PATHS.len(), 1i32..15), 6),
            steps in proptest::collection::vec(step(), 1..80),
        ) {
            let stack = |p: usize, count: i32| if VAULT_PATHS[p] == BREAD || VAULT_PATHS[p] == WATER { count } else { 1 };
            let mut rows: Vec<InventoryRow> = Vec::new();
            for (slot, (p, count)) in contents.iter().enumerate() {
                rows.push(InventoryRow {
                    location: "base".into(),
                    slot: slot as i32,
                    item_path: VAULT_PATHS[*p].into(),
                    count: stack(*p, *count),
                });
                if VAULT_PATHS[*p] == POUCH {
                    // A carried pouch starts with food and the NO DROP shirt in
                    // it, so the shared vault's rule is tried from inside a bag.
                    rows.push(InventoryRow { location: format!("bag_{slot}"), slot: 0, item_path: BREAD.into(), count: *count });
                    rows.push(InventoryRow { location: format!("bag_{slot}"), slot: 2, item_path: NO_DROP.into(), count: 1 });
                }
            }
            let mut vault_rows: Vec<BankItemRow> = Vec::new();
            for (slot, (p, count)) in banked.iter().enumerate() {
                vault_rows.push(BankItemRow { bag_slot: -1, slot: slot as i32, item_path: VAULT_PATHS[*p].into(), count: stack(*p, *count) });
                if VAULT_PATHS[*p] == POUCH {
                    vault_rows.push(BankItemRow { bag_slot: slot as i32, slot: 1, item_path: WATER.into(), count: *count });
                }
            }
            let mut inv = PlayerInventory::from_rows(&rows);
            let mut personal = ItemVault::from_rows(VaultKind::Personal, &vault_rows);
            let mut shared = ItemVault::new(VaultKind::Shared);
            let all = |inv: &PlayerInventory, a: &ItemVault, b: &ItemVault| {
                let mut out = totals(inv);
                for (path, count) in a.all_stacks().into_iter().chain(b.all_stacks()) {
                    *out.entry(path).or_insert(0) += u64::from(count);
                }
                out
            };
            let before = all(&inv, &personal, &shared);
            for step in steps {
                match &step {
                    Step::Move((src_loc, src_slot), (dst_loc, dst_slot)) => {
                        let _ = inv.move_across(src_loc, *src_slot, dst_loc, *dst_slot);
                    }
                    Step::StaleHandStore => {
                        if !inv.cursor.as_ref().is_some_and(|e| is_bag_item(&e.item_path)) {
                            inv.bags.insert(CURSOR_BAG_KEY, vec![None; 4]);
                        }
                    }
                    Step::Vault(to_shared, cell, to_cursor) => {
                        let vault = if *to_shared { &mut shared } else { &mut personal };
                        let (vault_before, inv_before) = (vault.clone(), inv.clone());
                        match vault.cursor_move(&mut inv, *cell, *to_cursor) {
                            Ok(moved) => {
                                // A change it does not report would never be
                                // marked dirty, so never saved. (The reverse
                                // does not hold: swapping two identical
                                // pouches moves both and changes nothing. And
                                // a stale store dropped from under the hand is
                                // not a change to anything that is saved.)
                                if *vault != vault_before || without_stale_store(&inv) != without_stale_store(&inv_before) {
                                    prop_assert!(moved.moved(), "an unreported change after {:?}", &step);
                                }
                            }
                            Err(_) => {
                                prop_assert_eq!(&*vault, &vault_before, "a refused {:?} changed the vault", &step);
                                prop_assert_eq!(&inv, &inv_before, "a refused {:?} changed the inventory", &step);
                            }
                        }
                    }
                }
                prop_assert_eq!(all(&inv, &personal, &shared), before.clone(), "after {:?}", &step);
                vault_is_sound(&personal)?;
                vault_is_sound(&shared)?;
                // The hand's contents exist exactly while the hand holds a bag
                // (an empty Vec for an empty bag is fine).
                if !inv.cursor.as_ref().is_some_and(|e| is_bag_item(&e.item_path)) {
                    prop_assert!(!inv.bag_key_is_nonempty(CURSOR_BAG_KEY), "contents in hand with no bag, after {:?}", &step);
                }
            }
        }

        #[test]
        fn moves_never_create_or_destroy_items(
            contents in proptest::collection::vec((0usize..PATHS.len(), 1i32..6), BASE_SLOT_COUNT),
            moves in proptest::collection::vec((location(), location()), 1..40),
        ) {
            let mut rows: Vec<InventoryRow> = contents
                .iter()
                .enumerate()
                .map(|(slot, (p, count))| InventoryRow {
                    location: "base".into(),
                    slot: slot as i32,
                    item_path: PATHS[*p].into(),
                    // Swords and pouches do not stack.
                    count: if *p >= 2 { 1 } else { *count },
                })
                .collect();
            // Every pouch starts with food in its first slots, so moving or
            // lifting a pouch carries contents from the first move on.
            for (slot, (p, count)) in contents.iter().enumerate() {
                if *p == 3 {
                    for inner in 0..3 {
                        rows.push(InventoryRow {
                            location: format!("bag_{slot}"),
                            slot: inner,
                            item_path: PATHS[inner as usize % 2].into(),
                            count: *count,
                        });
                    }
                }
            }
            let mut inv = PlayerInventory::from_rows(&rows);
            let before = totals(&inv);
            for ((src_loc, src_slot), (dst_loc, dst_slot)) in moves {
                let _ = inv.move_across(&src_loc, src_slot, &dst_loc, dst_slot);
                prop_assert_eq!(totals(&inv), before.clone(), "after {} {} to {} {}", src_loc, src_slot, dst_loc, dst_slot);
            }
        }
    }
}
