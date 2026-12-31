//! Passwords: what one may be, and hashing them with Argon2.
//!
//! A hash is slow on purpose, some tens of milliseconds of one core. It is made
//! on threads kept for such work, `AT_ONCE` of them at a time and the rest in
//! line. Until 2026-12-31 it was made on the threads that carry the world, and
//! somebody who logged in again and again with their own password, which the
//! limit on wrong ones does not stop, held up the tick for everybody.

use super::{AuthError, AuthResult};
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHasher, SaltString},
    Argon2, PasswordHash, PasswordVerifier,
};
use tokio::sync::Semaphore;

const PASSWORD_MIN: usize = 8;
/// Longer than any password manager makes one. A hash reads all of it.
const PASSWORD_MAX: usize = 128;

/// Hashes made at a time.
const AT_ONCE: usize = 2;
static HASHING: Semaphore = Semaphore::const_new(AT_ONCE);

pub fn validate_password(pw: &str) -> AuthResult<()> {
    if pw.len() < PASSWORD_MIN {
        return Err(AuthError::InvalidInput(format!(
            "password must be at least {PASSWORD_MIN} characters"
        )));
    }
    if pw.len() > PASSWORD_MAX {
        return Err(AuthError::InvalidInput(format!(
            "password must be at most {PASSWORD_MAX} characters"
        )));
    }
    Ok(())
}

/// Does `work` on a thread of its own, when its turn comes.
async fn in_turn<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> AuthResult<R> {
    let turn = HASHING
        .acquire()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    tokio::task::spawn_blocking(move || {
        // The turn is over with the work, whatever becomes of who asked for it.
        let _turn = turn;
        work()
    })
    .await
    .map_err(|e| AuthError::Internal(e.into()))
}

/// `password` as it is kept.
pub(super) async fn hash(password: &str) -> AuthResult<String> {
    let password = password.to_string();
    in_turn(move || {
        let salt = SaltString::generate(&mut OsRng);
        let hash = Argon2::default().hash_password(password.as_bytes(), &salt)?;
        Ok(hash.to_string())
    })
    .await?
}

/// Whether `password` is the one `kept` is the hash of.
pub(super) async fn matches(password: &str, kept: &str) -> AuthResult<bool> {
    let (password, kept) = (password.to_string(), kept.to_string());
    in_turn(move || {
        let kept = PasswordHash::new(&kept)?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &kept)
            .is_ok())
    })
    .await?
}

/// Takes as long over `password` as it would if there were an account it was
/// for, so that how long the answer takes does not tell whether there is one.
pub(super) async fn matches_nobody(password: &str) -> AuthResult<()> {
    matches(password, dummy_login_hash()).await.map(|_| ())
}

/// A hash of the server's own to compare such a password with, made once.
#[expect(
    clippy::expect_used,
    reason = "a fixed input under the default parameters; Argon2 refuses only bad parameters"
)]
fn dummy_login_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(b"timing-equalizer", &salt)
            .expect("hash dummy password")
            .to_string()
    })
}

/// Makes that hash at startup, so that the first login for nobody does not
/// take twice as long and stand out.
pub fn warm_login_timing_defense() {
    let _ = dummy_login_hash();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    #[tokio::test]
    async fn a_password_matches_its_own_hash_and_no_other() {
        let kept = hash("password123").await.expect("hashed");
        assert!(matches("password123", &kept).await.expect("read"));
        assert!(!matches("password124", &kept).await.expect("read"));
        assert!(matches("password123", "not a hash").await.is_err());
        matches_nobody("password123")
            .await
            .expect("there is nobody");
    }

    #[test]
    fn a_password_is_neither_too_short_nor_without_end() {
        for (len, good) in [
            (PASSWORD_MIN - 1, false),
            (PASSWORD_MIN, true),
            (PASSWORD_MAX, true),
            (PASSWORD_MAX + 1, false),
        ] {
            assert_eq!(validate_password(&"a".repeat(len)).is_ok(), good, "{len}");
        }
    }

    /// A turn lasts as long as the work does, and not as long as somebody waits
    /// for it: a crowd that asked and hung up would have had them all at once.
    #[tokio::test]
    async fn no_more_than_two_are_at_work_at_a_time() {
        static AT_WORK: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        let work = || {
            MOST.fetch_max(1 + AT_WORK.fetch_add(1, SeqCst), SeqCst);
            std::thread::sleep(Duration::from_millis(30));
            AT_WORK.fetch_sub(1, SeqCst);
        };
        for patience in [Duration::from_millis(5), Duration::from_secs(60)] {
            let crowd = (0..8).map(|_| timeout(patience, in_turn(work)));
            futures_util::future::join_all(crowd).await;
        }
        assert!((1..=AT_ONCE).contains(&MOST.load(SeqCst)), "{MOST:?}");
    }

    /// Two hashes at a time at the most, off the threads that carry the world:
    /// on a runtime with one thread everything else goes on while they are made.
    #[tokio::test]
    async fn hashing_holds_nobody_up() {
        let kept = hash("password123").await.expect("hashed");

        // With every turn taken a password waits, to be compared or kept.
        let all = HASHING.acquire_many(AT_ONCE as u32).await.expect("open");
        let a_while = Duration::from_millis(300);
        let compared = timeout(a_while, matches("password123", &kept)).await;
        assert!(compared.is_err(), "compared out of turn");
        let hashed = timeout(a_while, hash("password123")).await;
        assert!(hashed.is_err(), "hashed out of turn");
        drop(all);

        let crowd = futures_util::future::join_all((0..6).map(|_| matches("password123", &kept)));
        tokio::pin!(crowd);
        let mut ticks = 0;
        let compared = loop {
            tokio::select! {
                compared = &mut crowd => break compared,
                () = sleep(Duration::from_millis(5)) => ticks += 1,
            }
        };
        assert!(compared.into_iter().all(|right| right.expect("read")));
        // (Made on this thread, they let it go round once.)
        assert!(ticks >= 3, "the world stood still: {ticks} ticks");
    }
}
