//! Server-side loot tables. Ported from
//! `Project_Dawn/data/loot_tables.gd` (`MobLootTables.TABLES`); the
//! `Project_Dawn` copy stays the runtime source for the client's
//! `ItemData` resources (the `.tres` files), but the rolling logic
//! that decides what drops moves server-side per sub-task 4.
//!
//! Item resolution: each entry's `item_path` is the `res://` path the
//! client `load()`s to get the `ItemData`. The server doesn't know or
//! care about the file contents — it just ships the path string.
//!
//! Mob → table lookup matches the GDScript semantics: exact match
//! first, falls back to a partial substring match (so "Decrepit
//! Skeleton" picks up the "Skeleton" table). Unknown mob names roll
//! the generic fallback table.

use super::groups::{GroupId, GroupManager};
use protocol::world::{Coins, EntityId, LOOT_BAG_ID_BASE};
use rand::Rng;
use renet::ClientId;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct LootEntry {
    pub item_path: &'static str,
    pub weight: f32,
    pub min_count: u32,
    pub max_count: u32,
}

#[derive(Debug, Clone)]
pub struct MobLootTable {
    pub rolls: u32,
    pub empty_weight: f32,
    pub entries: &'static [LootEntry],
}

/// One stack rolled into a live bag. `item_path` is the canonical
/// `res://` reference; the client maps it to an `ItemData` via `load()`.
#[derive(Debug, Clone)]
pub struct LootItemStack {
    pub item_path: String,
    pub count: u32,
    /// On a player corpse, the equipment slot this stack was worn in when its
    /// owner died (`None` if it was carried); looting puts it back on. Always
    /// `None` on a loot bag. Recorded by the server at death, never sent by a
    /// client.
    pub equip_slot: Option<u8>,
}

/// One server-owned loot bag. Lives in `tick::run`'s `HashMap<EntityId,
/// LootBag>` between spawn and despawn. Empty-bag and timer-expired
/// bags get fanned out as `EntityDespawn` and removed.
#[derive(Debug)]
pub struct LootBag {
    pub id: EntityId,
    pub pos: super::connection::Vec3f,
    pub items: Vec<LootItemStack>,
    /// Coin sitting on the corpse, rolled by mob tier at death. Credited
    /// to the looter (or split among the nearby group) on the first loot
    /// action, then zeroed. See `roll_coin_for_mob`.
    pub coins: Coins,
    /// PD_W0021 — the dead creature's display name, carried so every
    /// re-snapshot (AOI entry, item removed) can re-send it. The client
    /// renders a "<name>'s corpse" body from it instead of a golden orb.
    /// EMPTY for a player-dropped public bag (keeps the old sack visual).
    pub creature_name: String,
    /// The player credited with the kill that dropped this bag (top
    /// damager). `None` marks a public bag (e.g. a player-dropped item)
    /// that anyone in range may take.
    pub owner_killer: Option<ClientId>,
    /// Who may take from it, and who its coin is split between: that player and
    /// the group they were in when it died (`shared_with_the_group`). Empty for
    /// a public bag.
    pub rights: Vec<ClientId>,
    /// That group, if there was one: whose turns and loot mode it goes by,
    /// wherever the killer has gone since.
    pub group: Option<GroupId>,
    /// Round-robin claim. In a Round Robin group the first loot attempt
    /// assigns this corpse to the next eligible member (advancing the
    /// group's turn); only they may take its items. `None` = unclaimed,
    /// or no turn restriction (FFA / solo / public). Coin ignores this.
    pub assigned_looter: Option<ClientId>,
    pub spawned_at: Instant,
}

impl LootBag {
    pub fn new(
        pos: super::connection::Vec3f,
        items: Vec<LootItemStack>,
        coins: Coins,
        creature_name: String,
        owner_killer: Option<ClientId>,
        now: Instant,
    ) -> Self {
        Self {
            id: mint_bag_id(),
            pos,
            items,
            coins,
            creature_name,
            owner_killer,
            rights: owner_killer.into_iter().collect(),
            group: None,
            assigned_looter: None,
            spawned_at: now,
        }
    }

    /// Gives the killer's group, as it is now, rights to the kill. They keep
    /// them whoever leaves it afterwards: until 2026-12-31 rights went by the
    /// group of the moment, and a killer who left it had everybody else's
    /// share. Whoever joins it afterwards has none.
    pub fn shared_with_the_group(mut self, groups: &GroupManager) -> Self {
        if let Some(group) = self.owner_killer.and_then(|k| groups.group_of(k)) {
            self.rights = group.members.clone();
            self.group = Some(group.id);
        }
        self
    }

    /// A bag is empty (and should despawn) only once both its items and
    /// its coin are gone.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.coins == Coins::ZERO
    }

    /// Puts back what did not fit in the hands that took it: where it lay when
    /// one thing was taken (`from`), and after what is there when everything
    /// was. A bag nothing was taken from is as it was, so what everybody who
    /// looks into it has on their screen stays right.
    pub fn put_back(&mut self, stack: LootItemStack, from: Option<usize>) {
        let at = from.unwrap_or(self.items.len()).min(self.items.len());
        self.items.insert(at, stack);
    }

    /// Whether `looter` is allowed to take from this bag. Public bags
    /// (no owner) are open to anyone in range.
    pub fn can_loot(&self, looter: ClientId) -> bool {
        self.owner_killer.is_none() || self.rights.contains(&looter)
    }

    /// Wire-format conversion for `LootBagSpawn` payloads. The protocol
    /// variant uses `(String, u32)` pairs to keep bincode lean.
    pub fn snapshot(&self) -> Vec<(String, u32)> {
        self.items
            .iter()
            .map(|s| (s.item_path.clone(), s.count))
            .collect()
    }
}

static NEXT_BAG_ID: AtomicU64 = AtomicU64::new(LOOT_BAG_ID_BASE);

pub fn mint_bag_id() -> EntityId {
    NEXT_BAG_ID.fetch_add(1, Ordering::Relaxed)
}

/// Corpse / resurrection Slice 1 — corpses are persisted but mint their ids from
/// this same loot-bag partition, and the atomic resets to `LOOT_BAG_ID_BASE` on
/// restart. After boot-loading corpses, advance the minter past the highest
/// loaded id so a freshly-minted bag/corpse can never reuse a loaded corpse's id.
/// No-op when `max_id + 1` is below the current next.
pub fn reserve_bag_ids_through(max_id: EntityId) {
    NEXT_BAG_ID.fetch_max(max_id + 1, Ordering::Relaxed);
}

/// Roll a fresh bag's contents for `mob_name`. Returns `None` if the
/// roll produced zero stacks (the empty bucket won for every roll), so
/// the caller can skip the spawn entirely.
pub fn roll_for_mob(mob_name: &str) -> Option<Vec<LootItemStack>> {
    let mut rng = rand::thread_rng();
    let mut out: Vec<LootItemStack> = Vec::new();

    // Named / boss drops come first and are independent of the ordinary table:
    // a named mob still rolls its normal loot, and still drops its signature
    // item even if that roll comes up empty. Resolved from the nameplate rather
    // than an id because all three kill paths have only the name in scope; see
    // named::lookup_by_display_name.
    if let Some(named) = super::named::lookup_by_display_name(mob_name) {
        for path in &named.guaranteed_loot {
            out.push(LootItemStack {
                item_path: path.clone(),
                count: 1,
                equip_slot: None,
            });
        }
        for rare in &named.rare_loot {
            if rng.gen::<f32>() < rare.drop_chance {
                out.push(LootItemStack {
                    item_path: rare.path.clone(),
                    count: 1,
                    equip_slot: None,
                });
            }
        }
    }

    // Ordinary table roll. A mob with no table (which every named mob may well
    // be) still returns its named drops rather than nothing.
    let Some(table) = find_table(mob_name) else {
        return (!out.is_empty()).then_some(out);
    };
    for _ in 0..table.rolls {
        // Skip rolls where the entry pool is empty (shouldn't happen
        // for any authored table but keeps the loop robust).
        if table.entries.is_empty() {
            continue;
        }
        let total: f32 = table.empty_weight + table.entries.iter().map(|e| e.weight).sum::<f32>();
        let mut r: f32 = rng.gen_range(0.0..total);
        if r < table.empty_weight {
            continue;
        }
        r -= table.empty_weight;
        for entry in table.entries {
            if r < entry.weight {
                let count = rng.gen_range(entry.min_count..=entry.max_count.max(entry.min_count));
                out.push(LootItemStack {
                    item_path: entry.item_path.into(),
                    count,
                    equip_slot: None,
                });
                break;
            }
            r -= entry.weight;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn find_table(mob_name: &str) -> Option<&'static MobLootTable> {
    find_entry(mob_name).map(|(_, table)| table)
}

/// The `TABLES` entry a mob name resolves to: an exact match first, then a
/// case-insensitive substring match in either direction, in table order.
fn find_entry(mob_name: &str) -> Option<(&'static str, &'static MobLootTable)> {
    let lower = mob_name.to_lowercase();
    // Exact match first.
    for (key, table) in TABLES {
        if key.eq_ignore_ascii_case(mob_name) {
            return Some((key, table));
        }
    }
    // Partial substring match (matches the GDScript `containsn`
    // semantics — case-insensitive contains in either direction).
    for (key, table) in TABLES {
        let key_lower = key.to_lowercase();
        if lower.contains(&key_lower) || key_lower.contains(&lower) {
            return Some((key, table));
        }
    }
    None
}

/// Which species' item table a mob of this name rolls, by the species the
/// table belongs to ("Snake" for an adder), or `None` for a name with no
/// table. For the data checks that hold every authored mob name to the
/// species it is meant to be (`roam.rs`); the roll itself uses `find_table`.
#[cfg(test)]
pub fn table_key_for(mob_name: &str) -> Option<&'static str> {
    find_entry(mob_name).map(|(key, _)| match key {
        "Adder" | "Viper" => "Snake",
        other => other,
    })
}

// ── Coin drops (see docs/design/group_loot_and_coin.md) ───────────────
//
// Coin is rolled by mob tier on death and stored on the bag, separate
// from the item table. Wildlife/beasts drop none; humanoid + undead
// tiers scale by mob level per docs/concepts/world/currency.md. Amounts
// roll in copper and reduce to minimal coins via Coins::from_copper, so
// a named mob shows "~15 silver", not 1500 raw copper.

/// Case-insensitive substring markers for non-coin-dropping wildlife.
/// Everything else is treated as a humanoid/undead coin-dropper scaled
/// by level. Tunable; undead (skeleton/zombie) deliberately DO drop
/// coin. Uses the same loose substring match as the loot-table lookup,
/// so an off name ("Bearer") can misfire — keep the list specific.
const BEAST_NAMES: &[&str] = &[
    "wolf", "rat", "boar", "snake", "adder", "viper", "bear", "spider", "bat", "crawler", "wasp",
    "beetle", "lion", "tiger", "scorpion", "drake",
];

pub fn is_beast(mob_name: &str) -> bool {
    let lower = mob_name.to_lowercase();
    BEAST_NAMES.iter().any(|b| lower.contains(b))
}

/// Roll coin for a slain mob by tier. Returns `Coins::ZERO` for beasts.
/// Bands mirror currency.md's Loot Drops table; named/boss are
/// level-approximated until named mobs are flagged server-side.
pub fn roll_coin_for_mob(mob_name: &str, level: u32) -> Coins {
    if is_beast(mob_name) {
        return Coins::ZERO;
    }
    let mut rng = rand::thread_rng();
    let copper: i64 = if level <= 9 {
        // Low humanoid: 5–50c.
        rng.gen_range(5..=50)
    } else if level <= 19 {
        // Mid humanoid: 50–300c, ~20% chance of a little silver.
        let mut c: i64 = rng.gen_range(50..=300);
        if rng.gen_bool(0.20) {
            c += rng.gen_range(1..=3) * 100;
        }
        c
    } else if level <= 29 {
        // Named: 1–20s, ~15% chance of 1–2g.
        let mut c: i64 = rng.gen_range(1..=20) * 100;
        if rng.gen_bool(0.15) {
            c += rng.gen_range(1..=2) * 10_000;
        }
        c
    } else {
        // Boss: 1–10g, ~5% chance of 1p.
        let mut c: i64 = rng.gen_range(1..=10) * 10_000;
        if rng.gen_bool(0.05) {
            c += 1_000_000;
        }
        c
    };
    Coins::from_copper(copper)
}

// ── Authored tables (mirror of MobLootTables.TABLES) ──────────────────

#[rustfmt::skip]
const T_WOLF: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 0.5,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/wolf_meat.tres",         weight: 3.0, min_count: 1, max_count: 2 },
        LootEntry { item_path: "res://data/loot/items/damaged_wolf_pelt.tres", weight: 2.0, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/fresh_wolf_pelt.tres",   weight: 1.0, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/sinew.tres",             weight: 2.0, min_count: 1, max_count: 2 },
    ],
};

#[rustfmt::skip]
const T_SKELETON: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 1.0,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/bone_fragment.tres", weight: 3.0, min_count: 1, max_count: 2 },
        LootEntry { item_path: "res://data/loot/items/cloth_scraps.tres",  weight: 1.5, min_count: 1, max_count: 2 },
    ],
};

#[rustfmt::skip]
const T_GNOLL: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 0.5,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/cloth_scraps.tres", weight: 3.0, min_count: 1, max_count: 3 },
        LootEntry { item_path: "res://data/loot/items/gnoll_meat.tres",   weight: 2.0, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/gnoll_tooth.tres",  weight: 1.5, min_count: 1, max_count: 2 },
        LootEntry { item_path: "res://data/loot/items/sinew.tres",        weight: 1.0, min_count: 1, max_count: 1 },
    ],
};

#[rustfmt::skip]
const T_RAT: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 1.0,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/rat_meat.tres",      weight: 3.0, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/bone_fragment.tres", weight: 1.0, min_count: 1, max_count: 1 },
    ],
};

#[rustfmt::skip]
const T_BOAR: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 0.5,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/boar_hide.tres", weight: 2.5, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/wolf_meat.tres", weight: 2.0, min_count: 1, max_count: 2 },
        LootEntry { item_path: "res://data/loot/items/sinew.tres",     weight: 1.5, min_count: 1, max_count: 2 },
    ],
};

#[rustfmt::skip]
const T_SNAKE: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 0.5,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/snake_skin.tres",      weight: 2.5, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/snake_meat.tres",      weight: 2.0, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/snake_venom_sac.tres", weight: 0.8, min_count: 1, max_count: 1 },
    ],
};

#[rustfmt::skip]
const T_BEAR: MobLootTable = MobLootTable {
    rolls: 2,
    empty_weight: 0.3,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/bear_hide.tres", weight: 2.5, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/wolf_meat.tres", weight: 2.5, min_count: 2, max_count: 3 },
        LootEntry { item_path: "res://data/loot/items/sinew.tres",     weight: 2.0, min_count: 2, max_count: 3 },
    ],
};

#[rustfmt::skip]
const T_SPIDER: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 0.5,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/spiderling_silk.tres",  weight: 2.5, min_count: 1, max_count: 2 },
        LootEntry { item_path: "res://data/loot/items/spider_venom_sac.tres", weight: 1.0, min_count: 1, max_count: 1 },
    ],
};

#[rustfmt::skip]
const T_BAT: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 1.0,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/bat_blood.tres", weight: 2.0, min_count: 1, max_count: 1 },
        LootEntry { item_path: "res://data/loot/items/bat_wing.tres",  weight: 1.5, min_count: 1, max_count: 2 },
    ],
};

#[rustfmt::skip]
const T_ZOMBIE: MobLootTable = MobLootTable {
    rolls: 1,
    empty_weight: 1.0,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/cloth_scraps.tres",  weight: 3.0, min_count: 1, max_count: 3 },
        LootEntry { item_path: "res://data/loot/items/bone_fragment.tres", weight: 2.0, min_count: 1, max_count: 2 },
    ],
};

#[rustfmt::skip]
const T_BANDIT: MobLootTable = MobLootTable {
    rolls: 2,
    empty_weight: 0.5,
    entries: &[
        LootEntry { item_path: "res://data/loot/items/cloth_scraps.tres", weight: 3.0, min_count: 1, max_count: 3 },
        LootEntry { item_path: "res://data/loot/items/copper_ore.tres",   weight: 1.0, min_count: 1, max_count: 2 },
        LootEntry { item_path: "res://data/loot/items/metal_bits.tres",   weight: 1.5, min_count: 1, max_count: 3 },
        LootEntry { item_path: "res://data/loot/items/coal.tres",         weight: 1.0, min_count: 1, max_count: 2 },
    ],
};

const TABLES: &[(&str, &MobLootTable)] = &[
    ("Wolf", &T_WOLF),
    ("Skeleton", &T_SKELETON),
    ("Gnoll", &T_GNOLL),
    ("Rat", &T_RAT),
    ("Boar", &T_BOAR),
    ("Snake", &T_SNAKE),
    ("Bear", &T_BEAR),
    ("Spider", &T_SPIDER),
    ("Bat", &T_BAT),
    ("Zombie", &T_ZOMBIE),
    ("Bandit", &T_BANDIT),
    // The wandering snakes (wandering wildlife): an adder or a viper is a
    // snake by another name. Last, so no older name changes its table. (No
    // snake is a "Rattlesnake": "rat" would make it a rat here and for the
    // quest rule.)
    ("Adder", &T_SNAKE),
    ("Viper", &T_SNAKE),
];

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::world::IdKind;

    #[test]
    fn skeleton_partial_match_resolves() {
        // Starter zone has "Decrepit Skeleton" and "Rotting Skeleton".
        // Both must resolve to the Skeleton table via partial match.
        assert!(find_table("Decrepit Skeleton").is_some());
        assert!(find_table("Rotting Skeleton").is_some());
        assert!(find_table("Skeleton").is_some());
    }

    /// What did not fit goes back where it lay, so that a bag nothing was
    /// taken from is as it was: what the others who look into it have on
    /// their screens is not told them again.
    #[test]
    fn what_does_not_fit_goes_back_where_it_lay() {
        let stack = |path: &str| LootItemStack {
            item_path: path.into(),
            count: 1,
            equip_slot: None,
        };
        let things = ["a", "b", "c"].map(stack).to_vec();
        let pos = crate::world::connection::Vec3f::ZERO;
        let mut bag = LootBag::new(
            pos,
            things,
            Coins::ZERO,
            String::new(),
            None,
            Instant::now(),
        );
        let was = bag.snapshot();
        for i in 0..was.len() {
            let taken = bag.items.remove(i);
            bag.put_back(taken, Some(i));
            assert_eq!(bag.snapshot(), was, "one thing, from {i}");
        }
        for taken in std::mem::take(&mut bag.items) {
            bag.put_back(taken, None);
        }
        assert_eq!(bag.snapshot(), was, "all of it");
        // One that is no longer there to go back before.
        bag.items.clear();
        bag.put_back(stack("d"), Some(2));
        assert_eq!(bag.snapshot().len(), 1);
    }

    #[test]
    fn bandit_match_resolves() {
        assert!(find_table("Bandit Scout").is_some());
    }

    #[test]
    fn unknown_mob_returns_no_loot() {
        assert!(roll_for_mob("Unknown Test Mob").is_none());
    }

    /// A named mob always drops its signature item, even though no loot table
    /// is keyed to its nameplate. Before this, the drop existed only in
    /// client-side data that launcher mode never ran, which is why Rotfang's
    /// fang never appeared.
    #[test]
    fn named_mob_always_drops_its_guaranteed_item() {
        let drops = roll_for_mob("Rotfang the Feared").expect("named drops");
        assert!(
            drops
                .iter()
                .any(|d| d.item_path == "res://data/loot/items/rotfangs_fang.tres"),
            "guaranteed fang missing from {drops:?}"
        );
    }

    /// The guaranteed drop must be reliable, not probabilistic. Rolling many
    /// times, it appears every single time; the rare collar (30%) appears at
    /// least sometimes but not always.
    #[test]
    fn guaranteed_is_always_and_rare_is_sometimes() {
        let mut rare_seen = 0;
        const N: usize = 400;
        for _ in 0..N {
            let drops = roll_for_mob("Rotfang the Feared").expect("named drops");
            assert!(
                drops
                    .iter()
                    .any(|d| d.item_path.ends_with("rotfangs_fang.tres")),
                "guaranteed drop must appear on every kill"
            );
            if drops
                .iter()
                .any(|d| d.item_path.ends_with("predators_collar.tres"))
            {
                rare_seen += 1;
            }
        }
        // 30% over 400 rolls: seeing none or all would mean the chance is not
        // being applied. Bounds are wide enough not to flake.
        assert!(
            rare_seen > 20 && rare_seen < N - 20,
            "rare drop seen {rare_seen}/{N}, expected roughly 30%"
        );
    }

    /// An ordinary mob is unaffected by any of this.
    #[test]
    fn ordinary_mob_gets_no_named_drops() {
        let drops = roll_for_mob("Plague Rat").unwrap_or_default();
        assert!(
            !drops.iter().any(|d| d.item_path.contains("rotfangs_fang")),
            "ordinary mobs must not receive named drops"
        );
    }

    #[test]
    fn minted_bag_ids_partition_above_enemies() {
        let a = mint_bag_id();
        let b = mint_bag_id();
        assert_eq!(IdKind::of(a), IdKind::Bag);
        assert!(b > a);
    }

    fn empty_bag(owner: Option<ClientId>) -> LootBag {
        LootBag::new(
            super::super::connection::Vec3f::ZERO,
            vec![],
            Coins::ZERO,
            String::new(),
            owner,
            Instant::now(),
        )
    }

    #[test]
    fn beasts_drop_no_coin() {
        assert_eq!(roll_coin_for_mob("Dire Wolf", 5), Coins::ZERO);
        assert_eq!(roll_coin_for_mob("Cave Bat", 18), Coins::ZERO);
        assert!(is_beast("Giant Rat"));
        assert!(!is_beast("Gnoll Raider"));
        assert!(!is_beast("Decrepit Skeleton"), "undead drop coin");
    }

    #[test]
    fn low_humanoid_coin_in_band() {
        for _ in 0..100 {
            let c = roll_coin_for_mob("Bandit Scout", 5).total_copper();
            assert!((5..=50).contains(&c), "low-humanoid copper {c} out of band");
        }
    }

    #[test]
    fn mid_humanoid_coin_in_band() {
        for _ in 0..100 {
            let c = roll_coin_for_mob("Gnoll Raider", 15).total_copper();
            // 50–300c base, plus an optional 100–300c silver bonus.
            assert!(
                (50..=600).contains(&c),
                "mid-humanoid copper {c} out of band"
            );
        }
    }

    #[test]
    fn boss_coin_is_gold_scale() {
        for _ in 0..100 {
            let c = roll_coin_for_mob("Ancient Warlord", 35).total_copper();
            // 1–10g, plus a rare +1p.
            assert!(c >= 10_000, "boss copper {c} below floor");
            assert!(c <= 100_000 + 1_000_000, "boss copper {c} above ceiling");
        }
    }

    #[test]
    fn public_bag_loots_for_anyone() {
        let bag = empty_bag(None).shared_with_the_group(&GroupManager::new());
        assert!(bag.can_loot(1) && bag.can_loot(99));
    }

    #[test]
    fn owned_bag_loots_only_for_owner_when_solo() {
        let bag = empty_bag(Some(7)).shared_with_the_group(&GroupManager::new());
        assert!(bag.can_loot(7));
        assert!(!bag.can_loot(8), "a stranger must not loot a solo kill");
    }

    #[test]
    fn owned_bag_loots_for_group_mates() {
        // 7 invites 8; both end up in one group. A kill by 7 is lootable
        // by 8, but not by an ungrouped stranger (9).
        let mut gm = GroupManager::new();
        gm.record_invite(7, 8);
        assert!(gm.accept(8, 7).is_some());
        let bag = empty_bag(Some(7)).shared_with_the_group(&gm);
        assert!(bag.can_loot(7));
        assert!(bag.can_loot(8), "a group-mate must be able to loot");
        assert!(!bag.can_loot(9), "a non-member must not loot");
    }
}
