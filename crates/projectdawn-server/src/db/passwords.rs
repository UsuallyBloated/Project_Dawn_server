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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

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

    /// Two hashes at a time at the most, off the threads that carry the world:
    /// on a runtime with one thread everything else goes on while they are made.
    #[tokio::test]
    async fn hashing_holds_nobody_up() {
        static NOW: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        let slow = || {
            in_turn(|| {
                MOST.fetch_max(NOW.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(60));
                NOW.fetch_sub(1, Ordering::SeqCst);
            })
        };
        let crowd = tokio::spawn(futures_util::future::join_all((0..6).map(|_| slow())));
        let mut ticks = 0;
        while !crowd.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
            ticks += 1;
        }
        let made = crowd.await.expect("the crowd was seen to");
        assert!(made.len() == 6 && made.iter().all(Result::is_ok));
        // (Made on this thread, they let it go round once.)
        assert!(ticks >= 3, "the world stood still: {ticks} ticks");
        assert!(MOST.load(Ordering::SeqCst) <= AT_ONCE);
    }
}
