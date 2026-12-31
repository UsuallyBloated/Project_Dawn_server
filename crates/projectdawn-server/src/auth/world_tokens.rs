//! How many ways into the world one account is given.
//!
//! A world token opens one session from one address, and is good for half a
//! minute. For every address that knocks with one the world keeps a place at
//! its door until the login is finished or the token has run out: 4,096 of
//! them, for everybody together (`renetcode`). Until 2026-12-31 an account was
//! given as many tokens as it asked for, so one modified client could fill the
//! door and keep it full, and nobody else could log in.
//!
//! It holds whatever `PD_NO_RATE_LIMIT` says: that switch is for people who
//! mistype a password on their first evening, and nobody honest comes here
//! twenty times in a minute.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Tokens one account is given in a `WINDOW`. Somebody whose last body is still
/// in the world is refused for half a minute, and may well try every few
/// seconds.
const TOKENS: u32 = 20;
const WINDOW: Duration = Duration::from_secs(60);

/// Once this many accounts are remembered, the ones whose window is over are
/// forgotten.
const PRUNE_AT: usize = 1024;

/// What each account has had: when its window began, and how many since.
#[derive(Debug, Default)]
pub(super) struct WorldTokenBudget(Mutex<HashMap<i64, (Instant, u32)>>);

impl WorldTokenBudget {
    /// Whether `account` may have another token, which it then has had.
    pub(super) fn take(&self, account: i64, now: Instant) -> bool {
        // A poisoned lock still holds a usable map of counts.
        let mut had = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let over = |began: Instant| now.saturating_duration_since(began) >= WINDOW;
        if had.len() >= PRUNE_AT {
            had.retain(|_, (began, _)| !over(*began));
        }
        let (began, tokens) = had.entry(account).or_insert((now, 0));
        if over(*began) {
            (*began, *tokens) = (now, 0);
        }
        *tokens = tokens.saturating_add(1);
        // One line when it runs out, not one for every try after that.
        if *tokens == TOKENS + 1 {
            tracing::info!(
                account_id = account,
                tokens = TOKENS,
                window_secs = WINDOW.as_secs(),
                "no more world tokens for this account until its minute is over"
            );
        }
        *tokens <= TOKENS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_has_its_tokens_and_no_more_until_its_minute_is_over() {
        let budget = WorldTokenBudget::default();
        let t = Instant::now();
        for i in 0..TOKENS {
            assert!(budget.take(1, t), "token {i}");
        }
        assert!(!budget.take(1, t));
        assert!(budget.take(2, t), "another account has its own");
        let almost = t + WINDOW - Duration::from_millis(1);
        assert!(!budget.take(1, almost), "asking again buys nothing");
        assert!(budget.take(1, t + WINDOW));
    }

    /// Forgetting is for the ones whose minute is over, or a crowd of accounts
    /// would give everybody a new budget.
    #[test]
    fn a_crowd_of_accounts_gives_nobody_a_new_budget() {
        let budget = WorldTokenBudget::default();
        let t = Instant::now();
        while budget.take(0, t) {}
        for account in 1..=2 * PRUNE_AT as i64 {
            budget.take(account, t);
        }
        assert!(!budget.take(0, t));
        budget.take(-1, t + WINDOW);
        assert_eq!(budget.0.lock().unwrap().len(), 1, "and then they are");
    }
}
