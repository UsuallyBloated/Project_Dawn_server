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
use std::collections::{HashMap, HashSet};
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

/// How many bodies the characters of one account may leave lying about,
/// besides the one just left. A body lies for a week and a death can cost its
/// owner nothing (none of the first four levels loses experience), so without
/// a limit one client could heap them up where everybody arrives: a feather
/// had for nothing and thrown away in the air is a death every three seconds
/// (found 2026-12-30 by the review of the free deeds). By account and not by
/// character, since characters cost nothing either, and a new one after every
/// ten bodies would leave the same heap. A knob; nobody in play comes near it.
pub const MAX_OLD_CORPSES_PER_ACCOUNT: usize = 10;

/// One server-owned player corpse. Lives in `tick::run`'s
/// `HashMap<EntityId, Corpse>` between creation/boot-load and decay/retrieval.
// `zone` / `items` / `coins` are persisted now but only consumed in Slice 2
// (corpse retrieval) and a future corpse-locate; Slice 1 is render-only.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct Corpse {
    pub id: EntityId,
    pub owner_char: i64,
    /// The account that character is on, by which bodies are counted
    /// ([`MAX_OLD_CORPSES_PER_ACCOUNT`]).
    pub owner_account: i64,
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
        owner_account: i64,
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
            owner_account,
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

    /// How much its owner would come back for: what the things and the coin
    /// on it are worth (`items::worth`), then the experience a resurrection
    /// would still give back, then how many things there are, then how new it
    /// is. By the id and not by `spawned_at`, which a restart makes the same
    /// for all of them; ids only rise.
    fn worth(&self) -> (i64, i32, usize, EntityId) {
        let things = self.items.iter().fold(0i64, |sum, stack| {
            let each = super::items::worth(&stack.item_path);
            sum.saturating_add(each.saturating_mul(i64::from(stack.count)))
        });
        let refund = if self.resurrected { 0 } else { self.lost_xp };
        (
            things.saturating_add(self.coins.total_copper()),
            refund,
            self.items.len(),
            self.id,
        )
    }

    /// What is on it, in words, for the line that says it is gone.
    pub fn in_words(&self) -> String {
        let things = match self.items.len() {
            0 => None,
            1 => Some("one thing".to_string()),
            n => Some(format!("{n} things")),
        };
        match (things, self.coins.total_copper() > 0) {
            (None, false) => "nothing".into(),
            (None, true) => "some coin".into(),
            (Some(things), false) => things,
            (Some(things), true) => format!("{things} and some coin"),
        }
    }
}

/// The bodies of `account`'s characters but for `newest`, the one just left.
fn old_ones(
    corpses: &HashMap<EntityId, Corpse>,
    account: i64,
    newest: EntityId,
) -> impl Iterator<Item = &Corpse> {
    corpses
        .values()
        .filter(move |c| c.owner_account == account && c.id != newest)
}

/// Whether more than [`MAX_OLD_CORPSES_PER_ACCOUNT`] lie there besides `newest`.
pub fn too_many(corpses: &HashMap<EntityId, Corpse>, account: i64, newest: EntityId) -> bool {
    old_ones(corpses, account, newest).count() > MAX_OLD_CORPSES_PER_ACCOUNT
}

/// Whose those bodies are, each character once: who to ask the database about
/// (`db::deleted_among`) before one of them goes.
pub fn old_owners(corpses: &HashMap<EntityId, Corpse>, account: i64, newest: EntityId) -> Vec<i64> {
    let owners: HashSet<i64> = old_ones(corpses, account, newest)
        .map(|c| c.owner_char)
        .collect();
    owners.into_iter().collect()
}

/// The body that goes when `account`'s characters have left too many: one of a
/// `deleted` character's, which nobody can ever loot, before any other, then
/// the one with the least on it. A character's dearest body, if anything on it
/// is worth something, goes only when nothing else is left, or ten forgotten
/// bodies of one character would cost another the only thing it has. Never
/// `newest`: the body just left is what its owner is raised from, however
/// little is on it, and it can go at the next death.
pub fn one_too_many(
    corpses: &HashMap<EntityId, Corpse>,
    account: i64,
    newest: EntityId,
    deleted: &HashSet<i64>,
) -> Option<EntityId> {
    if !too_many(corpses, account, newest) {
        return None;
    }
    let mut dearest = HashMap::new();
    for c in old_ones(corpses, account, newest) {
        let best = dearest.entry(c.owner_char).or_insert_with(|| c.worth());
        *best = c.worth().max(*best);
    }
    let last_to_go = |c: &Corpse| {
        let worth = c.worth();
        worth.0 > 0 && dearest.get(&c.owner_char) == Some(&worth)
    };
    old_ones(corpses, account, newest)
        .min_by_key(|c| (!deleted.contains(&c.owner_char), last_to_go(c), c.worth()))
        .map(|c| c.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOB: i64 = 70;
    const HIS_ACCOUNT: i64 = 7;
    const LOAF: &str = "res://data/loot/items/bread_loaf.tres";
    const SWORD: &str = "res://data/loot/items/iron_short_sword.tres";
    const FEATHER: &str = "res://data/loot/items/griffon_feather.tres";
    const CONJURED: &str = "res://data/loot/items/conjured_bread.tres";
    const FLAMEBRAND: &str = "res://data/loot/items/flamebrand.tres";
    const SHIRT: &str = "res://data/loot/items/ragged_shirt.tres";

    /// One of Bob's bodies, with one of each of `things` on it.
    fn body(id: EntityId, things: &[&str]) -> Corpse {
        let items = things
            .iter()
            .map(|path| LootItemStack {
                item_path: (*path).into(),
                count: 1,
                equip_slot: None,
            })
            .collect();
        Corpse::new(
            id,
            BOB,
            HIS_ACCOUNT,
            "Bob".into(),
            String::new(),
            Vec3f::ZERO,
            items,
            Coins::ZERO,
            0,
            false,
            Instant::now(),
        )
    }

    fn lay(corpses: &mut HashMap<EntityId, Corpse>, body: Corpse) {
        corpses.insert(body.id, body);
    }

    /// Which body goes now that `newest` has been left, with nobody deleted.
    fn goes(corpses: &HashMap<EntityId, Corpse>, newest: EntityId) -> Option<EntityId> {
        one_too_many(corpses, HIS_ACCOUNT, newest, &HashSet::new())
    }

    /// An account's characters leave ten bodies besides the newest, and what
    /// goes is the one with the least to come back for: an empty one before
    /// any with something on it, the oldest of equals first (by the id, since
    /// a restart gives all of them one time), and nobody else's.
    #[test]
    fn the_body_that_goes_is_the_one_with_the_least_on_it() {
        let mut corpses = HashMap::new();
        // The first death, with a sword; then ten with empty hands.
        lay(&mut corpses, body(1, &[SWORD]));
        for id in 2..=11 {
            lay(&mut corpses, body(id, &[]));
        }
        // Somebody else's bodies count for nothing here.
        for id in 100..130 {
            let mut other = body(id, &[]);
            other.owner_char = 80;
            other.owner_account = 8;
            lay(&mut corpses, other);
        }
        assert_eq!(goes(&corpses, 11), None, "ten may lie besides the newest");
        lay(&mut corpses, body(12, &[]));
        assert_eq!(goes(&corpses, 12), Some(2), "the oldest empty one");

        // The refund still on a body is worth coming back for, until it is
        // had; and somebody who died with empty hands is not left without the
        // body they would be raised from, though all the others hold more.
        for id in 2..=11 {
            let mut raised = body(id, &[]);
            raised.lost_xp = 400;
            raised.resurrected = id == 6;
            lay(&mut corpses, raised);
        }
        assert_eq!(goes(&corpses, 12), Some(6), "the one raised already");
        for id in 2..=11 {
            lay(&mut corpses, body(id, &[LOAF]));
        }
        assert_eq!(goes(&corpses, 12), Some(2), "never the one just left");
        lay(&mut corpses, body(13, &[]));
        assert_eq!(goes(&corpses, 13), Some(12), "which can go at the next");
    }

    /// By what the things are worth and not by how many there are: with stacks
    /// counted, a body with a sword on it went before nine with a free feather
    /// each (review, 2026-12-30). What can be had again for nothing counts for
    /// nothing, and a quest's one reward for more than any price.
    #[test]
    fn a_body_is_worth_what_the_things_on_it_are() {
        let mut corpses = HashMap::new();
        lay(&mut corpses, body(1, &[SWORD]));
        for id in 2..=10 {
            lay(&mut corpses, body(id, &[FEATHER, CONJURED, CONJURED]));
        }
        lay(&mut corpses, body(11, &[LOAF, LOAF, LOAF]));
        assert_eq!(goes(&corpses, 99), Some(2), "a feather before the sword");
        for id in 2..=10 {
            lay(&mut corpses, body(id, &[SWORD, SWORD]));
        }
        assert_eq!(goes(&corpses, 99), Some(11), "three loaves before one");
        lay(&mut corpses, body(11, &[FLAMEBRAND]));
        assert_eq!(goes(&corpses, 99), Some(1), "no price is not no worth");
        // Coin counts for what it is.
        let mut purse = body(1, &[]);
        purse.coins.gold = 3;
        assert_eq!(purse.in_words(), "some coin");
        lay(&mut corpses, purse);
        assert_eq!(goes(&corpses, 99), Some(2), "two swords before it");
        assert_eq!(body(3, &[]).in_words(), "nothing");
        assert_eq!(body(3, &[LOAF]).in_words(), "one thing");
        let mut full = body(3, &[SWORD, LOAF]);
        full.coins.copper = 1;
        assert_eq!(full.in_words(), "2 things and some coin");

        use crate::world::items;
        assert_eq!(items::worth(FEATHER), 0, "a free deed");
        assert_eq!(items::worth(CONJURED), 0, "conjured food");
        assert_eq!(items::worth(SHIRT), 1, "a starting kit is given once");
        assert!(items::worth(LOAF) > 0);
        let dearest = items::all_paths()
            .into_iter()
            .filter_map(items::lookup)
            .map(|i| i64::from(i.vendor_price))
            .max();
        assert!(Some(items::worth(FLAMEBRAND)) > dearest);
        assert!(Some(items::worth("res://nowhere.tres")) > dearest);
    }

    /// The count is the account's: a new character after every ten bodies
    /// would leave the same heap. Of its bodies a deleted character's go
    /// first, whatever is on them, since nobody can ever loot them.
    #[test]
    fn a_new_character_leaves_no_new_ten_and_a_deleted_ones_go_first() {
        let mut corpses = HashMap::new();
        for id in 1..=10 {
            let mut theirs = body(id, &[SWORD]);
            theirs.owner_char = BOB + (id as i64 % 3);
            lay(&mut corpses, theirs);
        }
        lay(&mut corpses, body(11, &[]));
        assert_eq!(goes(&corpses, 11), None);
        lay(&mut corpses, body(12, &[]));
        assert_eq!(goes(&corpses, 12), Some(11), "three characters, one count");
        let deleted = HashSet::from([BOB + 2]);
        assert_eq!(
            one_too_many(&corpses, HIS_ACCOUNT, 12, &deleted),
            Some(2),
            "the oldest of the deleted one's, sword and all"
        );
        let mut owners = old_owners(&corpses, HIS_ACCOUNT, 12);
        owners.sort_unstable();
        assert_eq!(owners, [BOB, BOB + 1, BOB + 2], "who is asked about, once");
    }

    /// Ten bodies one character has forgotten do not cost another the only
    /// body it has, though each of the ten is worth more (review,
    /// 2026-12-30): what goes is another of the ten.
    #[test]
    fn a_characters_only_gear_outlasts_anothers_forgotten_bodies() {
        const HER: i64 = BOB + 1;
        let mut corpses = HashMap::new();
        for id in 1..=10 {
            lay(&mut corpses, body(id, &[LOAF]));
        }
        let mut hers = body(11, &[SHIRT]);
        hers.owner_char = HER;
        lay(&mut corpses, hers);
        let mut naked = body(12, &[]);
        naked.owner_char = HER;
        lay(&mut corpses, naked);
        assert_eq!(goes(&corpses, 12), Some(1), "one of the ten, not her shirt");
        // An empty body is nobody's dearest, though it be the only one its
        // character has: it goes before any of them.
        let mut a_thirds = body(12, &[]);
        a_thirds.owner_char = BOB + 2;
        lay(&mut corpses, a_thirds);
        lay(&mut corpses, body(13, &[]));
        assert_eq!(goes(&corpses, 13), Some(12));
        // With one dear body each and nothing else, the least of them goes.
        for id in 1..=12 {
            let mut one_each = body(id, if id == 5 { &[LOAF] } else { &[SWORD] });
            one_each.owner_char = BOB + id as i64;
            lay(&mut corpses, one_each);
        }
        assert_eq!(goes(&corpses, 13), Some(5));
    }
}
