//! What one account may ask of the login port, and how often.
//!
//! These are for somebody whose password is right, whom the limit on wrong ones
//! does not stop. Each leaves something behind that is everybody's: a session
//! or a character is a write, and the database has one writer, which the
//! world's saves need too; and for every address that knocks with a world token
//! the world keeps a place at its door until the login is finished or the token
//! has run out, half a minute later: 4,096 of them, for everybody together
//! (`renetcode`). Until 2026-12-31 an account had as many of each as it asked
//! for, and one modified client could keep the writer, or the door, for itself.
//!
//! They hold whatever `PD_NO_RATE_LIMIT` says: that switch is for people who
//! mistype a password on their first evening, and nobody honest comes near
//! these.

use crate::error::{AuthError, AuthResult};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// What an account can ask for so many times and no more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Ask {
    /// A session, with the right password.
    Session,
    /// A character made, or one deleted.
    Character,
    /// A way into the world. Somebody whose last body is still in it is refused
    /// for half a minute, and may well try every few seconds.
    WorldToken,
}

impl Ask {
    /// How many, in how long.
    const fn budget(self) -> (u32, Duration) {
        match self {
            Ask::Session => (10, Duration::from_secs(60)),
            Ask::Character => (30, Duration::from_secs(600)),
            Ask::WorldToken => (20, Duration::from_secs(60)),
        }
    }

    const fn refusal(self) -> &'static str {
        match self {
            Ask::Session => "You have logged in too many times. Please wait a minute and try again.",
            Ask::Character => {
                "You have made or deleted too many characters. Please wait ten minutes and try again."
            }
            Ask::WorldToken => {
                "You have tried to enter the world too many times. Please wait a minute and try again."
            }
        }
    }
}

/// Once this many accounts are remembered, the ones whose time is over are
/// forgotten.
const PRUNE_AT: usize = 1024;

/// What each account has had of each: since when, and how many.
#[derive(Debug, Default)]
pub(super) struct AccountBudget(Mutex<HashMap<(i64, Ask), (Instant, u32)>>);

impl AccountBudget {
    /// One more of `ask` for `account`, if it may have it.
    pub(super) fn take(&self, account: i64, ask: Ask, now: Instant) -> AuthResult<()> {
        let over =
            |ask: Ask, since: Instant| now.saturating_duration_since(since) >= ask.budget().1;
        // A poisoned lock still holds a usable map of counts.
        let mut had = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if had.len() >= PRUNE_AT {
            had.retain(|(_, ask), (since, _)| !over(*ask, *since));
        }
        let (since, times) = had.entry((account, ask)).or_insert((now, 0));
        if over(ask, *since) {
            (*since, *times) = (now, 0);
        }
        *times = times.saturating_add(1);
        let (most, window) = ask.budget();
        if *times <= most {
            return Ok(());
        }
        // One line when it runs out, not one for every try after that.
        if *times == most + 1 {
            tracing::info!(
                account_id = account,
                ask = ?ask,
                most,
                window_secs = window.as_secs(),
                "an account has asked for as many as it may have"
            );
        }
        Err(AuthError::RateLimited(ask.refusal().into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Ask; 3] = [Ask::Session, Ask::Character, Ask::WorldToken];

    #[test]
    fn an_account_has_so_many_of_each_until_its_time_is_over() {
        for ask in ALL {
            let budget = AccountBudget::default();
            let t = Instant::now();
            let (most, window) = ask.budget();
            for i in 0..most {
                assert!(budget.take(1, ask, t).is_ok(), "{ask:?} {i}");
            }
            let refused = budget.take(1, ask, t);
            assert!(matches!(refused, Err(AuthError::RateLimited(_))), "{ask:?}");
            for other in ALL.into_iter().filter(|o| *o != ask) {
                assert!(budget.take(1, other, t).is_ok(), "{other:?} after {ask:?}");
            }
            assert!(
                budget.take(2, ask, t).is_ok(),
                "another account has its own"
            );
            let almost = t + window - Duration::from_millis(1);
            assert!(budget.take(1, ask, almost).is_err(), "asking buys nothing");
            assert!(budget.take(1, ask, t + window).is_ok(), "{ask:?}");
        }
    }

    /// Forgetting is for the ones whose time is over, or a crowd of accounts
    /// would give everybody a new budget.
    #[test]
    fn a_crowd_of_accounts_gives_nobody_a_new_budget() {
        let budget = AccountBudget::default();
        let t = Instant::now();
        for ask in ALL {
            while budget.take(0, ask, t).is_ok() {}
        }
        for account in 1..=2 * PRUNE_AT as i64 {
            let _ = budget.take(account, Ask::WorldToken, t);
        }
        for ask in ALL {
            assert!(budget.take(0, ask, t).is_err(), "{ask:?}");
        }
        let a_minute_on = t + Duration::from_secs(60);
        assert!(budget.take(-1, Ask::Session, a_minute_on).is_ok());
        assert_eq!(
            budget.0.lock().unwrap().len(),
            2,
            "and then they are, all but the one whose ten minutes are not over"
        );
    }
}
