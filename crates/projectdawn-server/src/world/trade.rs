//! PD_W0028 — player-to-player trading, slice 1 (docs/design/trade_window.md).
//!
//! Escrow by LOCKING, not by moving: an offered item never leaves its
//! owner's inventory. A session records `(location, slot)` REFERENCES, and
//! every other inventory intent that touches a locked slot is refused while
//! the trade is open (`is_locked`, checked by the world loop's inventory steps through `tick::trading::trade_locked`). There is therefore
//! no moment where an item exists only inside a session object — a server
//! crash mid-trade loses the trade, never an item.
//!
//! This module is deliberately dumb data + reference bookkeeping so it unit
//! tests without a world: everything that needs the real inventory (peeks,
//! bag-empty checks, capacity, the commit itself) lives in tick/trading.rs next to
//! the state it reads. The single most important rule lives here though:
//! EVERY offer edit clears BOTH accepts (the anti-bait-and-switch law).

use protocol::world::{CoinAmount, Coins};
use renet::ClientId;
use std::collections::HashMap;

/// Window slots per side (decided 2026-09-19).
pub const TRADE_SLOTS: usize = 8;
/// Session range in meters, checked every tick (decided 2026-09-19; the
/// user flags 10 m as far — tuning candidate after the first playtest,
/// probably downward toward the 6 m UI-interact feel).
pub const TRADE_RANGE: f32 = 10.0;
/// How long what one side offers must have stood as it is before the other
/// side's accept counts, in ticks: a second.
///
/// Every edit clears both accepts, but an accept says nothing of what its
/// sender was looking at. One pressed while the goods lay there, and landing a
/// moment after they were taken back, closed the trade on nothing; a modified
/// client could try for that moment as often as it liked, and see it come up
/// (found 2026-12-31). A second is longer than a message takes there and back
/// (what it takes is added, `accept`), and leaves the other player most of it
/// to look.
///
/// In ticks and not by the clock, because the picture of the change leaves at
/// the end of its tick and the accepts are read at the top of one: a tick that
/// stood for two seconds over the database is one tick, and not two seconds in
/// which anybody could have looked.
pub const STANDS_STILL: u64 = 20;

/// One offered stack: a reference into the OWNER's inventory plus a
/// snapshot of what was there at offer time. The partner is shown the
/// snapshot, and the commit hands over the live slot only if it still holds
/// exactly that item and count: locks stop the slot being moved or consumed,
/// but loot or a purchase top-up can still merge into the same stack, and a
/// reference could in principle come to name something else. Either would
/// change what moves after both accepts, a bait-and-switch nobody clicked.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub location: String,
    pub slot: u32,
    pub item_path: String,
    pub count: u32,
}

#[derive(Debug, Clone)]
pub struct TradeSide {
    pub cid: ClientId,
    pub offers: [Option<Offer>; TRADE_SLOTS],
    pub coins: Coins,
    pub accepted: bool,
    /// The tick in which what this side offers last changed (`STANDS_STILL`).
    pub changed: Option<u64>,
    /// The tick in which they last typed more coin than they have, if no amount
    /// has been taken since: until they have heard so their window shows that one,
    /// and they still offer the one before it.
    pub overdrawn: Option<u64>,
}

impl TradeSide {
    fn new(cid: ClientId) -> Self {
        Self {
            cid,
            offers: Default::default(),
            coins: Coins::ZERO,
            accepted: false,
            changed: None,
            overdrawn: None,
        }
    }

    pub fn offered_slots(&self) -> impl Iterator<Item = &Offer> {
        self.offers.iter().flatten()
    }
}

#[derive(Debug, Clone)]
pub struct TradeSession {
    pub a: TradeSide,
    pub b: TradeSide,
    /// The tick in which it was opened.
    pub opened: u64,
}

impl TradeSession {
    pub fn side_of(&self, cid: ClientId) -> Option<&TradeSide> {
        if self.a.cid == cid {
            Some(&self.a)
        } else if self.b.cid == cid {
            Some(&self.b)
        } else {
            None
        }
    }

    pub fn side_of_mut(&mut self, cid: ClientId) -> Option<&mut TradeSide> {
        if self.a.cid == cid {
            Some(&mut self.a)
        } else if self.b.cid == cid {
            Some(&mut self.b)
        } else {
            None
        }
    }

    /// The anti-bait-and-switch law: any edit to either side clears BOTH
    /// accept states. Every mutating method below routes through this.
    fn clear_accepts(&mut self) {
        self.a.accepted = false;
        self.b.accepted = false;
    }
}

/// Why a trade action was refused. The text is shown to the player as is
/// (`handlers::send_refusal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TradeError {
    #[error("that item is already offered")]
    AlreadyOffered,
    #[error("you are already trading")]
    AlreadyTrading,
    #[error("what they offer has just changed. Look at it again before you accept")]
    JustChanged,
    #[error("this trade has only just been opened. Look at it before you accept")]
    JustOpened,
    #[error("no such trade slot")]
    NoSuchSlot,
    #[error("you are not trading")]
    NotTrading,
    #[error(
        "you do not have the coins you typed, so you still offer what you offered before. Look at it again before you accept"
    )]
    Overdrawn,
    #[error("they are busy")]
    PartnerBusy,
    #[error("you cannot trade with yourself")]
    SelfTrade,
    #[error("that trade slot is empty")]
    SlotEmpty,
    #[error("that trade slot is taken")]
    SlotTaken,
}

/// All open sessions plus the one-session-per-player index. Owned by the
/// tick loop like `GroupManager`.
#[derive(Debug, Default)]
pub struct TradeManager {
    sessions: HashMap<u64, TradeSession>,
    by_cid: HashMap<ClientId, u64>,
    next_id: u64,
    /// How many ticks of the world have gone by (`next_tick`).
    tick: u64,
}

impl TradeManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// A tick of the world is over, and what changed in it is on its way to
    /// both sides.
    pub fn next_tick(&mut self) {
        self.tick += 1;
    }

    /// Open a session between two players (instant open — decided
    /// 2026-09-19, no accept prompt). Refuses self-trade and either party
    /// already being in a session (one session per player, which is also
    /// what makes "the same slot cannot enter a second session" free).
    pub fn open(&mut self, a: ClientId, b: ClientId) -> Result<(), TradeError> {
        if a == b {
            return Err(TradeError::SelfTrade);
        }
        if self.by_cid.contains_key(&a) {
            return Err(TradeError::AlreadyTrading);
        }
        if self.by_cid.contains_key(&b) {
            return Err(TradeError::PartnerBusy);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.sessions.insert(
            id,
            TradeSession {
                a: TradeSide::new(a),
                b: TradeSide::new(b),
                opened: self.tick,
            },
        );
        self.by_cid.insert(a, id);
        self.by_cid.insert(b, id);
        Ok(())
    }

    pub fn session_of(&self, cid: ClientId) -> Option<&TradeSession> {
        self.sessions.get(self.by_cid.get(&cid)?)
    }

    pub fn session_of_mut(&mut self, cid: ClientId) -> Option<&mut TradeSession> {
        self.sessions.get_mut(self.by_cid.get(&cid)?)
    }

    /// Record an offer. Validation of the referenced item (existence,
    /// bag-emptiness, cursor parking) happens in tick/trading.rs BEFORE this call,
    /// which also takes the item and count snapshot. Refuses a
    /// `(location, slot)` that is already offered by this player in any
    /// window slot: one reference, one offer.
    pub fn offer_item(
        &mut self,
        cid: ClientId,
        window_slot: usize,
        offer: Offer,
    ) -> Result<(), TradeError> {
        let session = self
            .sessions
            .get_mut(self.by_cid.get(&cid).ok_or(TradeError::NotTrading)?)
            .ok_or(TradeError::NotTrading)?;
        if window_slot >= TRADE_SLOTS {
            return Err(TradeError::NoSuchSlot);
        }
        let side = session.side_of_mut(cid).ok_or(TradeError::NotTrading)?;
        if side
            .offered_slots()
            .any(|o| o.location == offer.location && o.slot == offer.slot)
        {
            return Err(TradeError::AlreadyOffered);
        }
        if side.offers[window_slot].is_some() {
            return Err(TradeError::SlotTaken);
        }
        side.offers[window_slot] = Some(offer);
        side.changed = Some(self.tick);
        session.clear_accepts();
        Ok(())
    }

    pub fn retrieve_item(&mut self, cid: ClientId, window_slot: usize) -> Result<(), TradeError> {
        let session = self
            .sessions
            .get_mut(self.by_cid.get(&cid).ok_or(TradeError::NotTrading)?)
            .ok_or(TradeError::NotTrading)?;
        if window_slot >= TRADE_SLOTS {
            return Err(TradeError::NoSuchSlot);
        }
        let side = session.side_of_mut(cid).ok_or(TradeError::NotTrading)?;
        if side.offers[window_slot].take().is_none() {
            return Err(TradeError::SlotEmpty);
        }
        side.changed = Some(self.tick);
        session.clear_accepts();
        Ok(())
    }

    /// Absolute per-tier coin offer (wallet validation happens in tick/trading.rs,
    /// at offer time AND again at commit). A `CoinAmount`, so an offer can never
    /// hold a negative tier.
    pub fn offer_coins(&mut self, cid: ClientId, coins: CoinAmount) -> Result<(), TradeError> {
        let session = self
            .sessions
            .get_mut(self.by_cid.get(&cid).ok_or(TradeError::NotTrading)?)
            .ok_or(TradeError::NotTrading)?;
        let side = session.side_of_mut(cid).ok_or(TradeError::NotTrading)?;
        side.coins = coins.get();
        side.changed = Some(self.tick);
        side.overdrawn = None;
        session.clear_accepts();
        Ok(())
    }

    /// They typed more coin than they have, and what they offered before stands.
    pub fn overdrawn(&mut self, cid: ClientId) {
        let now = self.tick;
        if let Some(side) = self.session_of_mut(cid).and_then(|s| s.side_of_mut(cid)) {
            side.overdrawn = Some(now);
        }
    }

    /// Press Trade. Returns `true` when BOTH sides now stand accepted —
    /// the caller runs the commit in the same tick.
    ///
    /// Refused for `STANDS_STILL`, and the `there_and_back` ticks a message
    /// takes to this player and an answer from them, after anything that what
    /// they were looking at may have been older than: the trade opened (one
    /// closed and another put in its place in a tick had the accept of the
    /// first), what the other side offers changed, or an amount of their own
    /// refused.
    pub fn accept(&mut self, cid: ClientId, there_and_back: u64) -> Result<bool, TradeError> {
        let session = self
            .sessions
            .get_mut(self.by_cid.get(&cid).ok_or(TradeError::NotTrading)?)
            .ok_or(TradeError::NotTrading)?;
        let (mine, theirs) = if session.a.cid == cid {
            (&session.a, &session.b)
        } else {
            (&session.b, &session.a)
        };
        let just_now = |tick: u64| {
            self.tick.saturating_sub(tick) < STANDS_STILL.saturating_add(there_and_back)
        };
        if just_now(session.opened) {
            return Err(TradeError::JustOpened);
        }
        if theirs.changed.is_some_and(just_now) {
            return Err(TradeError::JustChanged);
        }
        if mine.overdrawn.is_some_and(just_now) {
            return Err(TradeError::Overdrawn);
        }
        session
            .side_of_mut(cid)
            .ok_or(TradeError::NotTrading)?
            .accepted = true;
        Ok(session.a.accepted && session.b.accepted)
    }

    /// Clear both accepts of the session covering `cid` — the commit's
    /// keep-the-window-open failure paths (capacity, coin coverage) use
    /// this so a failed commit never leaves a stale accept standing.
    pub fn clear_accepts_of(&mut self, cid: ClientId) {
        if let Some(s) = self.session_of_mut(cid) {
            s.a.accepted = false;
            s.b.accepted = false;
        }
    }

    /// Drop the session covering `cid` (cancel, commit-complete, range,
    /// death, disconnect — every exit path). Returns the session so the
    /// caller can notify both parties. Unlocking is implicit: locks are
    /// derived from live sessions, so a removed session holds nothing.
    pub fn close(&mut self, cid: ClientId) -> Option<TradeSession> {
        let id = self.by_cid.remove(&cid)?;
        let session = self.sessions.remove(&id)?;
        self.by_cid.remove(&session.a.cid);
        self.by_cid.remove(&session.b.cid);
        Some(session)
    }

    /// Is `(location, slot)` of `cid`'s inventory locked by an open trade?
    /// The lock set is derived from the offer set, no second copy to drift.
    /// Besides each offered slot it covers the bag around it: a bag's
    /// contents live under `bag_<k>`, keyed by the base slot `k` holding the
    /// bag, and a full bag moves with its contents (re-keyed to its new
    /// slot). So an offer inside `bag_<k>` locks base slot `k` (moving or
    /// swapping that bag would re-point the offer at another bag's item),
    /// and an offered empty bag at base `k` locks every `bag_<k>` slot
    /// against the player's own moves. The placer (loot, purchases, grants)
    /// does not consult locks, so the commit re-checks every offer anyway.
    pub fn is_locked(&self, cid: ClientId, location: &str, slot: u32) -> bool {
        let bag_key = |loc: &str| loc.strip_prefix("bag_").and_then(|k| k.parse::<u32>().ok());
        let asked_bag = bag_key(location);
        self.session_of(cid)
            .and_then(|s| s.side_of(cid))
            .map(|side| {
                side.offered_slots().any(|o| {
                    (o.location == location && o.slot == slot)
                        || (location == "base" && bag_key(&o.location) == Some(slot))
                        || (o.location == "base" && asked_bag == Some(o.slot))
                })
            })
            .unwrap_or(false)
    }

    /// Every cid with an open session — the tick sweep iterates this to
    /// enforce range / liveness without borrowing the map mutably.
    pub fn open_session_cids(&self) -> Vec<(ClientId, ClientId)> {
        self.sessions.values().map(|s| (s.a.cid, s.b.cid)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(location: &str, slot: u32, count: u32) -> Offer {
        Offer {
            location: location.into(),
            slot,
            item_path: "res://x.tres".into(),
            count,
        }
    }

    #[test]
    fn open_refuses_self_and_busy() {
        let mut tm = TradeManager::new();
        assert_eq!(tm.open(1, 1).unwrap_err(), TradeError::SelfTrade);
        tm.open(1, 2).expect("first session opens");
        assert_eq!(tm.open(1, 3).unwrap_err(), TradeError::AlreadyTrading);
        assert_eq!(tm.open(3, 2).unwrap_err(), TradeError::PartnerBusy);
    }

    #[test]
    fn every_offer_edit_clears_both_accepts() {
        // The anti-bait-and-switch law, on all three edit paths.
        let mut tm = TradeManager::new();
        tm.open(1, 2).unwrap();
        let both_accepted_then = |tm: &mut TradeManager| {
            (0..STANDS_STILL).for_each(|_| tm.next_tick());
            tm.accept(1, 0).unwrap();
            assert!(
                tm.accept(2, 0).unwrap(),
                "both stand accepted before the edit"
            );
        };
        let assert_cleared = |tm: &TradeManager, edit: &str| {
            let s = tm.session_of(1).unwrap();
            assert!(
                !s.a.accepted && !s.b.accepted,
                "{edit} must clear BOTH accepts"
            );
        };
        both_accepted_then(&mut tm);
        tm.offer_item(1, 0, offer("base", 0, 1)).unwrap();
        assert_cleared(&tm, "offer_item");
        both_accepted_then(&mut tm);
        tm.offer_coins(
            2,
            CoinAmount::try_from(Coins {
                platinum: 0,
                gold: 1,
                silver: 0,
                copper: 0,
            })
            .unwrap(),
        )
        .unwrap();
        assert_cleared(&tm, "offer_coins");
        both_accepted_then(&mut tm);
        tm.retrieve_item(1, 0).unwrap();
        assert_cleared(&tm, "retrieve_item");
    }

    #[test]
    fn same_inventory_slot_cannot_be_offered_twice() {
        let mut tm = TradeManager::new();
        tm.open(1, 2).unwrap();
        tm.offer_item(1, 0, offer("base", 3, 5)).unwrap();
        assert_eq!(
            tm.offer_item(1, 1, offer("base", 3, 5)).unwrap_err(),
            TradeError::AlreadyOffered
        );
    }

    #[test]
    fn locks_are_derived_from_offers_and_die_with_the_session() {
        let mut tm = TradeManager::new();
        tm.open(1, 2).unwrap();
        tm.offer_item(1, 0, offer("bag_2", 4, 2)).unwrap();
        assert!(tm.is_locked(1, "bag_2", 4));
        assert!(!tm.is_locked(1, "bag_2", 5));
        assert!(!tm.is_locked(2, "bag_2", 4), "locks are per-owner");
        tm.retrieve_item(1, 0).unwrap();
        assert!(!tm.is_locked(1, "bag_2", 4), "retrieve unlocks");
        tm.offer_item(1, 0, offer("bag_2", 4, 2)).unwrap();
        let closed = tm.close(2).expect("close by either party");
        assert!(
            (closed.a.cid == 1 && closed.b.cid == 2) || (closed.a.cid == 2 && closed.b.cid == 1),
            "the closed session names both parties"
        );
        assert!(
            !tm.is_locked(1, "bag_2", 4),
            "a closed session holds nothing"
        );
        assert!(tm.session_of(1).is_none() && tm.session_of(2).is_none());
    }

    #[test]
    fn an_offer_locks_the_bag_around_it() {
        let mut tm = TradeManager::new();
        tm.open(1, 2).unwrap();
        // An item inside the bag at base 2: the bag itself may not move.
        tm.offer_item(1, 0, offer("bag_2", 0, 1)).unwrap();
        assert!(tm.is_locked(1, "base", 2), "the parent bag is locked");
        assert!(!tm.is_locked(1, "base", 3), "other base slots are free");
        assert!(
            !tm.is_locked(1, "bag_2", 1),
            "the bag's other slots are free"
        );
        // An empty bag at base 5: nothing may be put into it.
        tm.offer_item(1, 1, offer("base", 5, 1)).unwrap();
        assert!(
            tm.is_locked(1, "bag_5", 0),
            "an offered bag's slots are locked"
        );
        assert!(tm.is_locked(1, "bag_5", 3));
        assert!(!tm.is_locked(1, "bag_6", 0));
        assert!(!tm.is_locked(2, "base", 2), "locks are per-owner");
    }

    #[test]
    fn both_accepts_signal_commit_exactly_once() {
        let mut tm = TradeManager::new();
        tm.open(1, 2).unwrap();
        (0..STANDS_STILL).for_each(|_| tm.next_tick());
        assert!(!tm.accept(1, 0).unwrap(), "one accept is not a commit");
        assert!(
            tm.accept(2, 0).unwrap(),
            "the second accept completes the pair"
        );
    }

    /// The goods taken back in the moment before the other side's accept
    /// lands: it was pressed on what lay there before, and it does not count.
    /// Nor does one from somebody far away until they can have seen it.
    #[test]
    fn an_accept_counts_only_for_what_has_stood_still() {
        let coins = CoinAmount::try_from(Coins {
            platinum: 0,
            gold: 0,
            silver: 0,
            copper: 1,
        })
        .unwrap();
        type Edit = fn(&mut TradeManager, CoinAmount);
        let edits: [(&str, Edit); 3] = [
            ("taken back", |tm, _| tm.retrieve_item(1, 0).unwrap()),
            ("another put in", |tm, _| {
                tm.offer_item(1, 1, offer("base", 1, 1)).unwrap()
            }),
            ("the coin changed", |tm, coins| {
                tm.offer_coins(1, coins).unwrap()
            }),
        ];
        for (what, edit) in edits {
            for there_and_back in [0, 7] {
                let mut tm = TradeManager::new();
                tm.open(1, 2).unwrap();
                tm.offer_item(1, 0, offer("base", 0, 1)).unwrap();
                (0..100).for_each(|_| tm.next_tick());
                edit(&mut tm, coins);
                // The one who changed it knows what it is.
                assert_eq!(tm.accept(1, there_and_back), Ok(false), "{what}");
                for ago in 0..STANDS_STILL + there_and_back {
                    assert_eq!(
                        tm.accept(2, there_and_back),
                        Err(TradeError::JustChanged),
                        "{what}, {ago} ticks ago"
                    );
                    tm.next_tick();
                }
                assert!(!tm.session_of(2).unwrap().b.accepted, "{what}");
                assert_eq!(tm.accept(2, there_and_back), Ok(true), "{what}");
            }
        }
    }

    /// The trade closed and another opened in its place in one tick, with the
    /// other side's accept on its way: it was pressed on the first, and counts
    /// for nothing in the second.
    #[test]
    fn an_accept_does_not_count_in_a_trade_just_opened() {
        for there_and_back in [0, 7] {
            let mut tm = TradeManager::new();
            tm.open(1, 2).unwrap();
            (0..100).for_each(|_| tm.next_tick());
            tm.close(1);
            tm.open(1, 2).unwrap();
            for _ in 0..STANDS_STILL + there_and_back {
                for cid in [1, 2] {
                    assert_eq!(tm.accept(cid, there_and_back), Err(TradeError::JustOpened));
                }
                tm.next_tick();
            }
            assert_eq!(tm.accept(2, there_and_back), Ok(false));
            assert_eq!(tm.accept(1, there_and_back), Ok(true));
        }
    }

    /// Whoever typed more than they have still offers what they offered before,
    /// with the other amount in their window until they have heard: an accept
    /// pressed on that one does not count. One of an amount they do have does.
    #[test]
    fn nobody_accepts_by_an_amount_they_do_not_have() {
        let some = CoinAmount::try_from(Coins {
            platinum: 1,
            gold: 0,
            silver: 0,
            copper: 0,
        })
        .unwrap();
        for there_and_back in [0, 7] {
            let mut tm = TradeManager::new();
            tm.open(1, 2).unwrap();
            tm.offer_coins(1, some).unwrap();
            (0..100).for_each(|_| tm.next_tick());
            assert_eq!(tm.accept(2, there_and_back), Ok(false));
            tm.overdrawn(1);
            for _ in 0..STANDS_STILL + there_and_back {
                assert_eq!(tm.accept(1, there_and_back), Err(TradeError::Overdrawn));
                tm.next_tick();
            }
            assert_eq!(tm.accept(1, there_and_back), Ok(true));

            tm.overdrawn(1);
            assert_eq!(tm.accept(1, there_and_back), Err(TradeError::Overdrawn));
            tm.offer_coins(1, some).unwrap();
            assert_eq!(tm.accept(1, there_and_back), Ok(false));
        }
    }
}
