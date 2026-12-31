//! Server-owned player corpses (corpse / resurrection epic, Slice 1).
//!
//! A corpse is a persisted, owner-only [`super::loot::LootBag`]: on death a
//! player's gear (equipped + bags) and carried coin move onto a corpse that
//! sits where they died, the player respawns naked, and the corpse persists
//! across a server restart (DB-backed, see `db::{save_corpse, load_corpses,
//! delete_corpse}`) and decays harshly after [`CORPSE_LINGER_SECS`] (the row +
//! its items are deleted; unretrieved gear is gone for good).
//!
//! Ids are minted from the loot-bag id partition (`loot::mint_bag_id`) so the
//! client routes despawn / AOI exactly like a loot bag; a corpse is told apart
//! on spawn by the dedicated `CorpseSpawn` message. The boot loader advances the
//! shared `NEXT_BAG_ID` atomic past the max loaded corpse id (see
//! `loot::reserve_bag_ids_through`) so a fresh bag can't reuse a corpse id.

use protocol::world::{Coins, EntityId};
use std::collections::HashMap;
use std::time::Instant;

use super::connection::Vec3f;
use super::loot::LootItemStack;

/// How long a corpse lingers before it decays and its gear is lost for good.
/// 7 days, matching the EQ-authentic target: long enough that a friend who dies
/// deep can log off and do their corpse run the next evening. Was 300s (5 min)
/// through the corpse-epic playtests (short so a tester could watch it decay),
/// which lost gear permanently on a first bad death. Phase 4 revisits the exact
/// production value; this is the friends-build raise. Distinct from
/// `ENEMY_DESPAWN_LINGER_SECS` in `world/mod.rs` (5.0), which is dead-ENEMY
/// despawn timing (both were once named `CORPSE_LINGER_SECS`; renamed the enemy
/// one 2026-07-17 so a grep can't return both and edit the wrong one).
pub const CORPSE_LINGER_SECS: f32 = 604_800.0; // 7 days

/// How many bodies one character may leave lying about at a time. A body lies
/// for a week and a death can cost its owner nothing (none of the first four
/// levels loses experience), so without a limit one client could heap them up
/// where everybody arrives. Found 2026-12-30 by the review of the free deeds: a
/// feather had for nothing and thrown away in the air is a death every three
/// seconds. A knob; nobody in play comes near it.
pub const MAX_CORPSES_PER_CHARACTER: usize = 10;

/// One server-owned player corpse. Lives in `tick::run`'s
/// `HashMap<EntityId, Corpse>` between creation/boot-load and decay/retrieval.
// `zone` / `items` / `coins` are persisted now but only consumed in Slice 2
// (corpse retrieval) and a future corpse-locate; Slice 1 is render-only.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct Corpse {
    pub id: EntityId,
    pub owner_char: i64,
    /// Cached display name for the "<name>'s corpse" nameplate, so a corpse
    /// reloaded at boot can be labelled without a join to the owner.
    pub owner_name: String,
    pub zone: String,
    pub pos: Vec3f,
    pub items: Vec<LootItemStack>,
    pub coins: Coins,
    /// Slice 3 — the XP this death cost (nominal); a Cleric/Paladin res refunds a
    /// percentage of it. 0 for a grace / sub-level-5 death.
    pub lost_xp: i32,
    /// Slice 3 — set once a res has been accepted on this corpse, so it can't be
    /// resurrected twice (re-refunding XP). Persisted so a restart can't reset it.
    pub resurrected: bool,
    /// Decay clock. Set to creation time; on a boot-loaded corpse it is reset to
    /// boot time, so a restart restarts the linger rather than losing the corpse.
    pub spawned_at: Instant,
}

impl Corpse {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: EntityId,
        owner_char: i64,
        owner_name: String,
        zone: String,
        pos: Vec3f,
        items: Vec<LootItemStack>,
        coins: Coins,
        lost_xp: i32,
        resurrected: bool,
        now: Instant,
    ) -> Self {
        Self {
            id,
            owner_char,
            owner_name,
            zone,
            pos,
            items,
            coins,
            lost_xp,
            resurrected,
            spawned_at: now,
        }
    }

    /// How much its owner would come back for: the stacks on it (its coin
    /// counts as one), then the coin, then the experience a resurrection would
    /// still give back, then how new it is. The least of these goes first
    /// (`one_too_many`).
    fn worth(&self) -> (usize, i64, i32, Instant) {
        let copper = self.coins.total_copper();
        let refund = if self.resurrected { 0 } else { self.lost_xp };
        (
            self.items.len() + usize::from(copper > 0),
            copper,
            refund,
            self.spawned_at,
        )
    }
}

/// The body that goes when `owner` has left more than
/// [`MAX_CORPSES_PER_CHARACTER`]: the one with the least on it, and of equals
/// the oldest. The newest is asked like the rest, so a death with empty hands
/// never costs a body with something on it.
pub fn one_too_many(corpses: &HashMap<EntityId, Corpse>, owner: i64) -> Option<EntityId> {
    let own = || corpses.values().filter(move |c| c.owner_char == owner);
    if own().count() <= MAX_CORPSES_PER_CHARACTER {
        return None;
    }
    own().min_by_key(|c| c.worth()).map(|c| c.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn body(id: EntityId, owner: i64, stacks: usize, coins: Coins, at: Instant) -> Corpse {
        let items = (0..stacks)
            .map(|_| LootItemStack {
                item_path: "res://data/loot/items/bread_loaf.tres".into(),
                count: 1,
                equip_slot: None,
            })
            .collect();
        Corpse::new(
            id,
            owner,
            "Somebody".into(),
            String::new(),
            Vec3f::ZERO,
            items,
            coins,
            0,
            false,
            at,
        )
    }

    /// A character leaves at most ten bodies, and what goes is always the one
    /// with the least to come back for: an empty one before any with something
    /// on it, the oldest of equals first, and never anybody else's.
    #[test]
    fn the_body_that_goes_is_the_one_with_the_least_on_it() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut corpses = HashMap::new();
        let mut lay = |c: Corpse| corpses.insert(c.id, c);
        // The first death, with everything worn; then nine with empty hands.
        lay(body(1, 7, 12, Coins::ZERO, at(0)));
        for n in 2..=10 {
            lay(body(n, 7, 0, Coins::ZERO, at(n)));
        }
        // Somebody else's bodies count for nothing here.
        for n in 100..130 {
            lay(body(n, 8, 0, Coins::ZERO, at(0)));
        }
        assert_eq!(one_too_many(&corpses, 7), None, "ten may lie");

        // The eleventh: the oldest empty one goes, not the gear.
        corpses.insert(11, body(11, 7, 0, Coins::ZERO, at(11)));
        assert_eq!(one_too_many(&corpses, 7), Some(2));

        // Ten with something on them and a death with empty hands: that one.
        for n in 2..=10 {
            corpses.insert(n, body(n, 7, 1, Coins::ZERO, at(n)));
        }
        assert_eq!(one_too_many(&corpses, 7), Some(11));

        // One stack each, and one of them all coin: the coin stays.
        let purse = Coins {
            gold: 3,
            ..Coins::ZERO
        };
        corpses.insert(2, body(2, 7, 0, purse, at(2)));
        corpses.insert(11, body(11, 7, 1, Coins::ZERO, at(11)));
        assert_eq!(one_too_many(&corpses, 7), Some(3), "the oldest loaf goes");
        assert_eq!(one_too_many(&corpses, 9), None, "nobody's");
    }
}
