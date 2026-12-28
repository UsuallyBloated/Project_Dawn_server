//! SQLite pool, migrations, and every query: the auth service's (accounts,
//! sessions, characters; `AuthResult`) and the world's persistence (`DbResult`).
//!
//! Uses runtime-checked `sqlx::query`/`query_as` rather than the compile-time
//! `query!` macros so the build doesn't need a live DATABASE_URL.

use crate::error::{AuthError, AuthResult, DbError, DbResult};
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHasher, SaltString},
    Argon2, PasswordHash, PasswordVerifier,
};
use chrono::{DateTime, Duration, Utc};
use protocol::auth::CharacterSummary;
use protocol::world::Coins;
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::{sqlite::SqlitePoolOptions, FromRow, Row, SqlitePool};

pub const SESSION_TTL: Duration = Duration::minutes(30);

/// How often the auth service deletes expired session rows
/// (`purge_expired_sessions`). An expired row is already unredeemable
/// (`touch_session` refuses it); the purge keeps the table from growing by
/// one row per login for ever.
pub const SESSION_PURGE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// The most live (not soft-deleted) characters one account may hold; the
/// next `CharCreate` is refused until one is deleted. EQ's classic count per
/// server. A knob.
pub const MAX_CHARACTERS_PER_ACCOUNT: i64 = 8;

pub async fn open(database_url: &str) -> anyhow::Result<SqlitePool> {
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect(database_url)
        .await?;
    Ok(pool)
}

pub async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::migrate!("../../migrations").run(pool).await?;
    Ok(())
}

// ─── Account creation ────────────────────────────────────────────────────

const USERNAME_MIN: usize = 3;
/// Public so the login path can refuse a name no account could have before
/// it becomes a key in the limiter's account map.
pub const USERNAME_MAX: usize = 20;
const PASSWORD_MIN: usize = 8;

pub fn validate_username(name: &str) -> AuthResult<()> {
    if name.len() < USERNAME_MIN || name.len() > USERNAME_MAX {
        return Err(AuthError::InvalidInput(format!(
            "username must be {USERNAME_MIN}–{USERNAME_MAX} characters"
        )));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(AuthError::InvalidInput(
            "username may contain only letters, digits, and underscore".into(),
        ));
    }
    Ok(())
}

pub fn validate_password(pw: &str) -> AuthResult<()> {
    if pw.len() < PASSWORD_MIN {
        return Err(AuthError::InvalidInput(format!(
            "password must be at least {PASSWORD_MIN} characters"
        )));
    }
    Ok(())
}

pub async fn create_account(
    pool: &SqlitePool,
    username: &str,
    password: &str,
    email: Option<&str>,
) -> AuthResult<i64> {
    validate_username(username)?;
    validate_password(password)?;
    let hash = hash_password(password)?;

    let res =
        sqlx::query("INSERT INTO accounts (username, password_hash, email) VALUES (?1, ?2, ?3)")
            .bind(username)
            .bind(&hash)
            .bind(email)
            .execute(pool)
            .await;

    match res {
        Ok(out) => Ok(out.last_insert_rowid()),
        Err(sqlx::Error::Database(dbe)) if dbe.is_unique_violation() => Err(AuthError::NameTaken),
        Err(e) => Err(AuthError::from(e)),
    }
}

fn hash_password(password: &str) -> AuthResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)?
        .to_string())
}

// ─── Invite codes ────────────────────────────────────────────────────────
// The public hosting plan, slice 1: on a public port anyone can reach the
// auth service, so a registration can be made to need a code the operator
// minted (`PROJECTDAWN_REQUIRE_INVITE=1`; the `invite` bin mints them).

/// Random bytes in a code: 128 bits, shown as 32 lowercase hex characters.
pub const INVITE_CODE_BYTES: usize = 16;

/// The one line every bad code gets (unknown, spent, revoked, malformed), so
/// a reply never says which: a spent code is a valid one someone used.
pub const INVITE_REFUSAL: &str = "That invite code is not valid.";

/// A row of the `invites` table for the operator listing.
#[derive(Debug, Clone)]
pub struct InviteRow {
    pub code: String,
    pub created_at: String,
    pub note: Option<String>,
    pub redeemed_by: Option<String>,
    pub redeemed_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// What `revoke_invite` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeOutcome {
    Revoked,
    AlreadyRevoked,
    AlreadyRedeemed,
    NoSuchCode,
}

/// A code as typed, to the stored form: dashes and spaces dropped, lowercase,
/// and it must then be exactly the hex the mint produces. Anything else is
/// refused before the database is asked.
pub fn normalize_invite(raw: &str) -> AuthResult<String> {
    let code: String = raw
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if code.len() != INVITE_CODE_BYTES * 2 || !code.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AuthError::InviteInvalid(INVITE_REFUSAL.into()));
    }
    Ok(code)
}

/// Mint `count` codes with an optional operator memo, in one transaction.
/// Returned once; the table holds them, but the listing is for the operator.
pub async fn create_invites(
    pool: &SqlitePool,
    count: u32,
    note: Option<&str>,
) -> AuthResult<Vec<String>> {
    let mut codes = Vec::with_capacity(count as usize);
    let mut tx = pool.begin().await?;
    for _ in 0..count {
        let mut bytes = [0u8; INVITE_CODE_BYTES];
        OsRng.fill_bytes(&mut bytes);
        let code = hex::encode(bytes);
        sqlx::query("INSERT INTO invites (code, note) VALUES (?1, ?2)")
            .bind(&code)
            .bind(note)
            .execute(&mut *tx)
            .await?;
        codes.push(code);
    }
    tx.commit().await?;
    Ok(codes)
}

pub async fn list_invites(pool: &SqlitePool) -> AuthResult<Vec<InviteRow>> {
    let rows = sqlx::query(
        "SELECT i.code, i.created_at, i.note, i.redeemed_at, i.revoked_at,
                a.username AS redeemed_by
         FROM invites i LEFT JOIN accounts a ON a.id = i.redeemed_by
         ORDER BY i.created_at, i.code",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| InviteRow {
            code: r.get("code"),
            created_at: r.get("created_at"),
            note: r.get("note"),
            redeemed_by: r.get("redeemed_by"),
            redeemed_at: r.get("redeemed_at"),
            revoked_at: r.get("revoked_at"),
        })
        .collect())
}

/// Stop an unredeemed code working. A redeemed code is left alone: the
/// account it made exists, and that is a ban's job.
pub async fn revoke_invite(pool: &SqlitePool, raw: &str) -> AuthResult<RevokeOutcome> {
    let Ok(code) = normalize_invite(raw) else {
        return Ok(RevokeOutcome::NoSuchCode);
    };
    let row = sqlx::query("SELECT redeemed_at, revoked_at FROM invites WHERE code = ?1")
        .bind(&code)
        .fetch_optional(pool)
        .await?;
    let Some(row) = row else {
        return Ok(RevokeOutcome::NoSuchCode);
    };
    if row.get::<Option<DateTime<Utc>>, _>("redeemed_at").is_some() {
        return Ok(RevokeOutcome::AlreadyRedeemed);
    }
    if row.get::<Option<DateTime<Utc>>, _>("revoked_at").is_some() {
        return Ok(RevokeOutcome::AlreadyRevoked);
    }
    // The guard in the WHERE keeps a registration that lands between the read
    // above and this write from being revoked after the fact.
    let changed = sqlx::query(
        "UPDATE invites SET revoked_at = ?1
         WHERE code = ?2 AND redeemed_at IS NULL AND revoked_at IS NULL",
    )
    .bind(Utc::now())
    .bind(&code)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(if changed == 1 {
        RevokeOutcome::Revoked
    } else {
        RevokeOutcome::AlreadyRedeemed
    })
}

/// `create_account` gated by an invite code: the code is burned and the
/// account inserted in ONE transaction. The burn is a guarded UPDATE (unused
/// and unrevoked), so of two registrations racing on one code the second
/// finds it spent; and a refused name rolls the burn back, so the code is
/// still good for the retry. The validators run first, so a bad password
/// never touches the code either.
pub async fn create_account_with_invite(
    pool: &SqlitePool,
    username: &str,
    password: &str,
    email: Option<&str>,
    invite_code: &str,
) -> AuthResult<i64> {
    validate_username(username)?;
    validate_password(password)?;
    let code = normalize_invite(invite_code)?;
    let hash = hash_password(password)?;

    let mut tx = pool.begin().await?;
    let burned = sqlx::query(
        "UPDATE invites SET redeemed_at = ?1
         WHERE code = ?2 AND redeemed_at IS NULL AND revoked_at IS NULL",
    )
    .bind(Utc::now())
    .bind(&code)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if burned != 1 {
        // Dropping `tx` rolls back; nothing was written.
        return Err(AuthError::InviteInvalid(INVITE_REFUSAL.into()));
    }
    let res =
        sqlx::query("INSERT INTO accounts (username, password_hash, email) VALUES (?1, ?2, ?3)")
            .bind(username)
            .bind(&hash)
            .bind(email)
            .execute(&mut *tx)
            .await;
    let id = match res {
        Ok(out) => out.last_insert_rowid(),
        Err(sqlx::Error::Database(dbe)) if dbe.is_unique_violation() => {
            return Err(AuthError::NameTaken);
        }
        Err(e) => return Err(AuthError::from(e)),
    };
    sqlx::query("UPDATE invites SET redeemed_by = ?1 WHERE code = ?2")
        .bind(id)
        .bind(&code)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

// ─── Login & sessions ────────────────────────────────────────────────────

pub struct LoginOutcome {
    pub account_id: i64,
    pub is_gm: bool,
    pub session_token_hex: String,
}

#[derive(FromRow)]
struct AccountAuthRow {
    id: i64,
    password_hash: String,
    is_gm: bool,
    is_banned: bool,
    ban_reason: Option<String>,
}

/// A fixed, valid Argon2 PHC hash used only to burn the same CPU as a real
/// password verify when the username doesn't exist (see `verify_login`).
/// Computed once with the server's Argon2 params so its verify cost matches
/// production. The password it hashes is irrelevant — the verify always fails.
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

/// Precompute the timing-equalizer hash at startup so the first missing-user
/// login never pays the one-time `OnceLock` init cost (which would make that one
/// request ~2x Argon2 and stand out). Call once during boot.
pub fn warm_login_timing_defense() {
    let _ = dummy_login_hash();
}

pub async fn verify_login(
    pool: &SqlitePool,
    username: &str,
    password: &str,
) -> AuthResult<LoginOutcome> {
    let row: Option<AccountAuthRow> = sqlx::query_as(
        "SELECT id, password_hash, is_gm, is_banned, ban_reason
         FROM accounts WHERE username = ?1 COLLATE NOCASE",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;

    let row = match row {
        Some(r) => r,
        None => {
            // Enumeration defense (auth-timing): a missing username must cost the
            // same wall-clock as a wrong password. A real account runs an Argon2
            // verify below; without this, a missing account would return instantly,
            // letting an attacker distinguish "user exists" by response time. Burn
            // one dummy verify against a fixed valid hash, discard it, then fail
            // with the SAME error as a wrong password.
            #[expect(
                clippy::expect_used,
                reason = "dummy_login_hash is the server's own Argon2 output, always valid PHC"
            )]
            let _ = Argon2::default().verify_password(
                password.as_bytes(),
                &PasswordHash::new(dummy_login_hash()).expect("dummy hash is valid PHC"),
            );
            return Err(AuthError::AuthFailed);
        }
    };
    let parsed = PasswordHash::new(&row.password_hash)?;
    if Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_err()
    {
        return Err(AuthError::AuthFailed);
    }
    // The ban answers only AFTER the password is right. Answering before the
    // verify made a banned account distinguishable from a wrong password by
    // both its error code and its speed (no Argon2), which is an oracle for
    // "this account exists" that costs nothing to query. Now a stranger sees
    // AuthFailed at full cost whatever the account's state, and only its
    // owner, who knows the password, is told it is banned.
    if row.is_banned {
        return Err(AuthError::Banned(row.ban_reason.unwrap_or_default()));
    }

    let token = issue_session(pool, row.id).await?;

    sqlx::query("UPDATE accounts SET last_login = CURRENT_TIMESTAMP WHERE id = ?1")
        .bind(row.id)
        .execute(pool)
        .await?;

    Ok(LoginOutcome {
        account_id: row.id,
        is_gm: row.is_gm,
        session_token_hex: token,
    })
}

pub async fn issue_session(pool: &SqlitePool, account_id: i64) -> AuthResult<String> {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let token_hex = hex::encode(bytes);

    let now = Utc::now();
    let expires = now + SESSION_TTL;

    sqlx::query(
        "INSERT INTO sessions (token, account_id, issued_at, expires_at, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?3)",
    )
    .bind(&session_key(&bytes)[..])
    .bind(account_id)
    .bind(now)
    .bind(expires)
    .execute(pool)
    .await?;

    Ok(token_hex)
}

pub async fn touch_session(pool: &SqlitePool, token_hex: &str) -> AuthResult<i64> {
    let key = session_key(&decode_token(token_hex)?);
    let now = Utc::now();

    let row = sqlx::query(
        "SELECT s.account_id, s.expires_at, a.is_banned, a.ban_reason
         FROM sessions s JOIN accounts a ON a.id = s.account_id
         WHERE s.token = ?1",
    )
    .bind(&key[..])
    .fetch_optional(pool)
    .await?;

    let row = row.ok_or(AuthError::SessionExpired)?;
    let account_id: i64 = row.get("account_id");
    let expires_at: DateTime<Utc> = row.get("expires_at");

    if expires_at < now {
        return Err(AuthError::SessionExpired);
    }
    // A ban is enforced on every session redemption, not only at login. The
    // ban transaction purges the account's sessions, but a Login already in
    // flight reads `is_banned = false`, spends its Argon2 verify, and inserts
    // its session AFTER that purge committed. Without this check that session
    // would be good for its full TTL (character list, world token, the lot).
    if row.get::<bool, _>("is_banned") {
        let reason: Option<String> = row.get("ban_reason");
        return Err(AuthError::Banned(reason.unwrap_or_default()));
    }

    sqlx::query("UPDATE sessions SET last_seen = ?1 WHERE token = ?2")
        .bind(now)
        .bind(&key[..])
        .execute(pool)
        .await?;

    Ok(account_id)
}

pub async fn revoke_session(pool: &SqlitePool, token_hex: &str) -> AuthResult<()> {
    let key = session_key(&decode_token(token_hex)?);
    sqlx::query("DELETE FROM sessions WHERE token = ?1")
        .bind(&key[..])
        .execute(pool)
        .await?;
    Ok(())
}

/// Delete every session past its `expires_at` and say how many went. The auth
/// service runs it at boot and every `SESSION_PURGE_INTERVAL`.
pub async fn purge_expired_sessions(pool: &SqlitePool) -> DbResult<u64> {
    let res = sqlx::query("DELETE FROM sessions WHERE expires_at < ?1")
        .bind(Utc::now())
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

fn decode_token(token_hex: &str) -> AuthResult<[u8; 32]> {
    let v = hex::decode(token_hex).map_err(|_| AuthError::SessionExpired)?;
    let arr: [u8; 32] = v.try_into().map_err(|_| AuthError::SessionExpired)?;
    Ok(arr)
}

/// The key a session is stored under: the SHA-256 of the token the client
/// holds, never the token itself. A copy of the database (a backup, the
/// off-host copy, anyone who can read the file) therefore carries no
/// redeemable session, because redeeming one needs the preimage, which exists
/// only in the launcher that logged in. The token is 32 CSPRNG bytes, so the
/// hash needs no salt. Migration 0019 cleared the rows stored raw before this.
fn session_key(token: &[u8; 32]) -> [u8; 32] {
    Sha256::digest(token).into()
}

// ─── Characters ──────────────────────────────────────────────────────────

const CHAR_NAME_MIN: usize = 2;
const CHAR_NAME_MAX: usize = 24;

#[derive(FromRow)]
struct CharRow {
    id: i64,
    name: String,
    race: String,
    class: String,
    level: i32,
    zone: Option<String>,
}

pub async fn list_characters(
    pool: &SqlitePool,
    account_id: i64,
) -> AuthResult<Vec<CharacterSummary>> {
    let rows: Vec<CharRow> = sqlx::query_as(
        "SELECT id, name, race, class, level, zone
         FROM characters
         WHERE account_id = ?1 AND deleted_at IS NULL
         ORDER BY id ASC",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| CharacterSummary {
            id: r.id,
            name: r.name,
            race: r.race,
            class: r.class,
            level: r.level,
            zone: r.zone,
        })
        .collect())
}

pub async fn create_character(
    pool: &SqlitePool,
    account_id: i64,
    name: &str,
    race: &str,
    class: &str,
) -> AuthResult<i64> {
    // The wire carries the race and class as strings; only the creation
    // screen's own lists are accepted, so a modified launcher cannot be born
    // as a transformation (the Revenant has a stat block, and under the food
    // model it would have been starvation-immune for life) or as a class
    // that does not exist.
    if !crate::char_data::is_creation_race(race) {
        return Err(AuthError::InvalidInput("unknown race".into()));
    }
    if !crate::char_data::is_playable_class(class) {
        return Err(AuthError::InvalidInput("unknown class".into()));
    }
    let trimmed = name.trim();
    if trimmed.len() < CHAR_NAME_MIN || trimmed.len() > CHAR_NAME_MAX {
        return Err(AuthError::InvalidInput(format!(
            "character name must be {CHAR_NAME_MIN}–{CHAR_NAME_MAX} characters"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphabetic() || c == '\'' || c == '`')
    {
        return Err(AuthError::InvalidInput(
            "character name may contain only letters, apostrophes, and backticks".into(),
        ));
    }

    // Track 6 sub-task 2: compute race/class-derived base stats at
    // character creation. Without this, every fresh character starts
    // with the schema-default stats of 10 and max_hp=100, and the
    // server's HealthUpdate fan-out (now authoritative on the client)
    // would override the client's own apply_character with the wrong
    // values. Mirror of GDScript `PlayerStats.apply_character(race,
    // class, level=1)`.
    let computed = crate::char_data::compute(race, class, 1);

    // Bound from birth (user call 2026-10-05, spell batch step 1): every
    // character starts bound at the starter spawn, so Gate always has
    // somewhere to go and a bind is only ever replaced, never absent.
    let birth_bind = crate::world::STARTER_SPAWN;
    // The starting kit (world/starter_kit.rs) is written with the character,
    // in one transaction: a character never exists without it, and the item
    // ledger's `starter` rows land with the items so the books balance from
    // the first login.
    let Some(kit) = crate::world::starter_kit::starter_kit(class) else {
        return Err(AuthError::InvalidInput("unknown class".into()));
    };
    let mut tx = pool.begin().await?;
    let res = sqlx::query(
        "INSERT INTO characters (
            account_id, name, race, class, level, xp_to_next,
            base_strength, base_dexterity, base_agility,
            base_intelligence, base_wisdom, base_charisma,
            base_constitution,
            base_max_hp, base_max_mp, base_max_stamina,
            hp, mp, stamina,
            bind_x, bind_y, bind_z,
            alignment_score, alignment_seeded
         ) VALUES (
            ?1, ?2, ?3, ?4, 1, ?5,
            ?6, ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15,
            ?16, ?17, ?18,
            ?19, ?20, ?21,
            ?22, 1
         )",
    )
    .bind(account_id)
    .bind(trimmed)
    .bind(race)
    .bind(class)
    .bind(computed.xp_to_next)
    .bind(computed.stats.strength)
    .bind(computed.stats.dexterity)
    .bind(computed.stats.agility)
    .bind(computed.stats.intelligence)
    .bind(computed.stats.wisdom)
    .bind(computed.stats.charisma)
    .bind(computed.stats.constitution)
    .bind(computed.max_hp)
    .bind(computed.max_mp)
    .bind(computed.max_stamina)
    .bind(computed.max_hp)
    .bind(computed.max_mp)
    .bind(computed.max_stamina)
    .bind(birth_bind.x)
    .bind(birth_bind.y)
    .bind(birth_bind.z)
    // Alignment is the server's from birth (migration 0016): the class's
    // starting score, as the client's creation screen used to seed it.
    .bind(crate::world::alignment::starting_score(class))
    .execute(&mut *tx)
    .await;

    let char_id = match res {
        Ok(out) => out.last_insert_rowid(),
        Err(sqlx::Error::Database(dbe)) if dbe.is_unique_violation() => {
            return Err(AuthError::NameTaken)
        }
        Err(e) => return Err(AuthError::from(e)),
    };
    // The cap (`MAX_CHARACTERS_PER_ACCOUNT`) is counted AFTER the insert,
    // inside the transaction: the insert took the write lock, so the count
    // sees every committed character plus this one, and two creates racing on
    // one account cannot both read seven and both land. Over the cap, the
    // transaction is rolled back: no row, no kit, no ledger line.
    let live: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM characters WHERE account_id = ?1 AND deleted_at IS NULL",
    )
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if live > MAX_CHARACTERS_PER_ACCOUNT {
        tx.rollback().await?;
        return Err(AuthError::CharacterCapReached(format!(
            "This account already has {MAX_CHARACTERS_PER_ACCOUNT} characters. Delete one to make another."
        )));
    }
    let now = crate::world::ledger::unix_now_secs();
    let mut rows = Vec::with_capacity(kit.len());
    for (slot, item_path) in kit {
        sqlx::query(
            "INSERT INTO character_items (char_id, location, slot, item_path, count)
             VALUES (?1, 'equip', ?2, ?3, 1)",
        )
        .bind(char_id)
        .bind(i64::from(slot))
        .bind(item_path)
        .execute(&mut *tx)
        .await?;
        let mut row = crate::world::ledger::item_event(
            crate::world::ledger::ItemAction::Starter,
            item_path,
            1,
            1,
            Some("starting kit".to_string()),
        );
        row.at = now;
        row.char_id = char_id;
        rows.push(row);
    }
    write_item_events(&mut tx, &rows).await?;
    tx.commit().await?;
    Ok(char_id)
}

pub async fn delete_character(pool: &SqlitePool, account_id: i64, char_id: i64) -> AuthResult<()> {
    // Append _del_{id} to the name so the UNIQUE constraint frees the original
    // name for a new character without requiring a schema migration.
    let res = sqlx::query(
        "UPDATE characters
         SET deleted_at = CURRENT_TIMESTAMP,
             name = name || '_del_' || CAST(id AS TEXT)
         WHERE id = ?1 AND account_id = ?2 AND deleted_at IS NULL",
    )
    .bind(char_id)
    .bind(account_id)
    .execute(pool)
    .await?;

    if res.rows_affected() == 0 {
        return Err(AuthError::NotFound);
    }
    Ok(())
}

/// Confirm `char_id` belongs to `account_id` and is not soft-deleted.
/// Used by the auth handler before minting a world ConnectToken — without
/// this a logged-in player could request a token for *any* character.
pub async fn verify_char_owned(pool: &SqlitePool, account_id: i64, char_id: i64) -> AuthResult<()> {
    let row = sqlx::query(
        "SELECT 1 FROM characters
         WHERE id = ?1 AND account_id = ?2 AND deleted_at IS NULL",
    )
    .bind(char_id)
    .bind(account_id)
    .fetch_optional(pool)
    .await?;
    if row.is_none() {
        return Err(AuthError::NotFound);
    }
    Ok(())
}

/// Read an account's GM flag, to stamp into the world connect token. A missing
/// account reads as non-GM (defensive; the caller has already validated the
/// session, so the row should exist).
pub async fn account_is_gm(pool: &SqlitePool, account_id: i64) -> AuthResult<bool> {
    let row = sqlx::query("SELECT is_gm FROM accounts WHERE id = ?1")
        .bind(account_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| r.get::<bool, _>("is_gm")).unwrap_or(false))
}

/// Set (or clear) an account's GM flag by username. Returns the previous value,
/// or `None` if no such account. Backs the `grant_gm` bin and the is_gm-gate
/// integration test.
pub async fn set_account_gm(
    pool: &SqlitePool,
    username: &str,
    value: bool,
) -> AuthResult<Option<bool>> {
    let row = sqlx::query("SELECT id, is_gm FROM accounts WHERE username = ?1 COLLATE NOCASE")
        .bind(username)
        .fetch_optional(pool)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let id: i64 = row.get("id");
    let before: bool = row.get("is_gm");
    sqlx::query("UPDATE accounts SET is_gm = ?1 WHERE id = ?2")
        .bind(value)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(Some(before))
}

/// Read an account's ban flag, for the world server's connect-time check. A
/// missing account reads as banned (fail closed; the caller has just matched
/// the account to a character, so the row should exist).
pub async fn account_is_banned(pool: &SqlitePool, account_id: i64) -> AuthResult<bool> {
    let row = sqlx::query("SELECT is_banned FROM accounts WHERE id = ?1")
        .bind(account_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| r.get::<bool, _>("is_banned")).unwrap_or(true))
}

/// Every banned account id, for the world loop's ban sweep (which removes a
/// banned account's character that is already in the world). A handful of
/// rows at most; the sweep runs it every `BAN_SWEEP_INTERVAL`.
pub async fn banned_account_ids(pool: &SqlitePool) -> DbResult<Vec<i64>> {
    let rows = sqlx::query("SELECT id FROM accounts WHERE is_banned = 1")
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(|r| r.get::<i64, _>("id")).collect())
}

/// What `set_account_banned` did. `reason` is what is now STORED (trimmed,
/// bounded, or carried over from an earlier ban), which is what the player
/// will be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BanOutcome {
    pub account_id: i64,
    pub was_banned: bool,
    pub sessions_purged: u64,
    pub reason: Option<String>,
}

/// Longest ban reason stored. It is shown to the banned player at login.
pub const BAN_REASON_MAX: usize = 200;

/// Ban or unban an account by username (the `admin_account` bin). `is_banned`
/// has been ENFORCED at login since the auth schema (`verify_login` returns
/// `AuthError::Banned`), but nothing could set it. A ban writes the flag and
/// the reason AND deletes every session row for the account in ONE
/// transaction, so no session minted before the ban can be redeemed after
/// it. An unban clears the flag and the reason. `None` if no such account.
/// Re-banning an already banned account without a reason keeps the reason it
/// had (the operator is purging sessions again, not retracting the reason).
///
/// Where the ban bites: `verify_login` (no new session), `touch_session`
/// (no existing session can be redeemed, which also covers a login that was
/// in flight when the ban landed), the world server's connect check (a
/// connect token minted just before the ban), and the world loop's ban sweep
/// (`banned_account_ids`, every `BAN_SWEEP_INTERVAL`), which kicks a
/// character that is ALREADY in the world. So a ban reaches a live session
/// within about ten seconds, with no restart.
pub async fn set_account_banned(
    pool: &SqlitePool,
    username: &str,
    banned: bool,
    reason: Option<&str>,
) -> AuthResult<Option<BanOutcome>> {
    let row = sqlx::query(
        "SELECT id, is_banned, ban_reason FROM accounts WHERE username = ?1 COLLATE NOCASE",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let account_id: i64 = row.get("id");
    let was_banned: bool = row.get("is_banned");
    let existing: Option<String> = row.get("ban_reason");

    let reason: Option<String> = if banned {
        reason
            .map(|r| r.trim().chars().take(BAN_REASON_MAX).collect::<String>())
            .filter(|r| !r.is_empty())
            .or(if was_banned { existing } else { None })
    } else {
        None
    };

    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE accounts SET is_banned = ?1, ban_reason = ?2 WHERE id = ?3")
        .bind(banned)
        .bind(&reason)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    let sessions_purged = if banned {
        sqlx::query("DELETE FROM sessions WHERE account_id = ?1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
    } else {
        0
    };
    tx.commit().await?;

    Ok(Some(BanOutcome {
        account_id,
        was_banned,
        sessions_purged,
        reason,
    }))
}

/// One row for the `gm_actions` audit table: an authorized dev/GM command as
/// issued. Every current dev command acts on the issuer's own character, so
/// the target account is the actor and the target character is theirs.
#[derive(Debug, Clone)]
pub struct GmActionRow {
    pub actor_account: i64,
    pub target_char: i64,
    pub command: String,
    pub args: String,
}

/// Write a tick's worth of audit rows in ONE transaction (the table has
/// existed since the auth schema and sat empty until 2026-10-01). Read them
/// back with the `admin_report` bin.
///
/// Note for whoever builds an account-delete tool: `gm_actions` references
/// accounts and characters WITHOUT `ON DELETE CASCADE`, unlike every other
/// child table, so a delete has to decide what happens to these rows.
pub async fn record_gm_actions(pool: &SqlitePool, rows: &[GmActionRow]) -> DbResult<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for row in rows {
        sqlx::query(
            "INSERT INTO gm_actions (actor_account, target_account, target_char, command, args)
             VALUES (?1, ?1, ?2, ?3, ?4)",
        )
        .bind(row.actor_account)
        .bind(row.target_char)
        .bind(&row.command)
        .bind(&row.args)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// One row of the item ledger (`item_events`, migration 0017; the rules in
/// `world/ledger.rs`). Built by `world::ledger::item_event` / `coin_event`,
/// stamped with `at` and `char_id` when queued on the connection, and written
/// by `write_item_events` inside the transaction that persists the move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemEventRow {
    pub at: i64,
    pub char_id: i64,
    pub action: &'static str,
    pub item_path: Option<String>,
    pub count: i64,
    pub delta: i64,
    pub copper: i64,
    pub detail: Option<String>,
}

/// Write queued ledger rows inside a caller's transaction. Every transaction
/// that writes a character's stores calls this with that character's queue
/// (the store flush, the trade commit, the corpse loot, the death strip), so
/// a row is committed exactly when the move it describes is.
pub async fn write_item_events(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    rows: &[ItemEventRow],
) -> DbResult<()> {
    for row in rows {
        sqlx::query(
            "INSERT INTO item_events (at, char_id, action, item_path, count, delta, copper, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(row.at)
        .bind(row.char_id)
        .bind(row.action)
        .bind(&row.item_path)
        .bind(row.count)
        .bind(row.delta)
        .bind(row.copper)
        .bind(&row.detail)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// The ledger's prune, written so the books still balance afterwards: every
/// row older than `cutoff` is folded into one `carry` row per character and
/// item holding the folded sums (stamped `cutoff`), then deleted, in one
/// transaction. Returns (carry rows written, rows deleted). A character and
/// item whose old rows sum to nothing gets no carry row.
pub async fn fold_item_events_before(pool: &SqlitePool, cutoff: i64) -> DbResult<(u64, u64)> {
    let mut tx = pool.begin().await?;
    let carried = sqlx::query(
        "INSERT INTO item_events (at, char_id, action, item_path, count, delta, copper, detail)
         SELECT ?1, char_id, 'carry', item_path, 0, SUM(delta), SUM(copper), 'folded'
         FROM item_events
         WHERE at < ?1
         GROUP BY char_id, item_path
         HAVING SUM(delta) != 0 OR SUM(copper) != 0",
    )
    .bind(cutoff)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let deleted = sqlx::query("DELETE FROM item_events WHERE at < ?1")
        .bind(cutoff)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok((carried, deleted))
}

/// One place the books do not balance: an account whose ledger says it should
/// hold `ledger` of `item_path` (or that much copper, when `item_path` is
/// None) while its stores hold `held`.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct LedgerMismatch {
    pub account_id: i64,
    pub item_path: Option<String>,
    pub ledger: i64,
    pub held: i64,
}

/// The conservation query: for every account and item, the sum of `delta`
/// over its characters' ledger rows against the count in their inventories
/// and vaults, and the sum of `copper` against their wallets. Empty when the
/// books balance. Read-only; the daily sweep logs what it returns and
/// `admin_report` shows it.
pub async fn ledger_mismatches(pool: &SqlitePool) -> DbResult<Vec<LedgerMismatch>> {
    let mut out: Vec<LedgerMismatch> = sqlx::query_as(
        "WITH ledger AS (
            SELECT c.account_id AS account_id, e.item_path AS item_path, SUM(e.delta) AS delta
            FROM item_events e JOIN characters c ON c.id = e.char_id
            WHERE e.item_path IS NOT NULL
            GROUP BY c.account_id, e.item_path
         ),
         held_rows AS (
            SELECT c.account_id AS account_id, i.item_path AS item_path, i.count AS n
            FROM character_items i JOIN characters c ON c.id = i.char_id
            UNION ALL
            SELECT c.account_id, b.item_path, b.count
            FROM bank_items b JOIN characters c ON c.id = b.char_id
            UNION ALL
            SELECT a.account_id, a.item_path, a.count FROM account_bank_items a
         ),
         held AS (
            SELECT account_id, item_path, SUM(n) AS n FROM held_rows GROUP BY account_id, item_path
         ),
         keys AS (
            SELECT account_id, item_path FROM ledger
            UNION
            SELECT account_id, item_path FROM held
         )
         SELECT k.account_id AS account_id, k.item_path AS item_path,
                COALESCE(l.delta, 0) AS ledger, COALESCE(h.n, 0) AS held
         FROM keys k
         LEFT JOIN ledger l ON l.account_id = k.account_id AND l.item_path = k.item_path
         LEFT JOIN held h ON h.account_id = k.account_id AND h.item_path = k.item_path
         WHERE COALESCE(l.delta, 0) != COALESCE(h.n, 0)
         ORDER BY k.account_id, k.item_path",
    )
    .fetch_all(pool)
    .await?;
    let coins: Vec<LedgerMismatch> = sqlx::query_as(
        "WITH ledger AS (
            SELECT c.account_id AS account_id, SUM(e.copper) AS copper
            FROM item_events e JOIN characters c ON c.id = e.char_id
            GROUP BY c.account_id
         ),
         held AS (
            SELECT account_id,
                   SUM(platinum * 1000000 + gold * 10000 + silver * 100 + copper
                       + bank_platinum * 1000000 + bank_gold * 10000 + bank_silver * 100 + bank_copper) AS n
            FROM characters GROUP BY account_id
         )
         SELECT h.account_id AS account_id, NULL AS item_path,
                COALESCE(l.copper, 0) AS ledger, h.n AS held
         FROM held h LEFT JOIN ledger l ON l.account_id = h.account_id
         WHERE COALESCE(l.copper, 0) != h.n
         ORDER BY h.account_id",
    )
    .fetch_all(pool)
    .await?;
    out.extend(coins);
    Ok(out)
}

/// A ledger row as the operator reads it (`admin_report`), newest first.
#[derive(Debug, Clone, FromRow)]
pub struct ItemEventView {
    pub at: i64,
    pub char_name: Option<String>,
    pub action: String,
    pub item_path: Option<String>,
    pub count: i64,
    pub delta: i64,
    pub copper: i64,
    pub detail: Option<String>,
}

/// The newest `limit` ledger rows with the character's name (a LEFT JOIN, so
/// a row outlives its character). Read-only.
pub async fn recent_item_events(pool: &SqlitePool, limit: i64) -> DbResult<Vec<ItemEventView>> {
    let rows: Vec<ItemEventView> = sqlx::query_as(
        "SELECT e.at, c.name AS char_name, e.action, e.item_path, e.count, e.delta, e.copper, e.detail
         FROM item_events e LEFT JOIN characters c ON c.id = e.char_id
         ORDER BY e.id DESC LIMIT ?1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// A character's bind point: where `Respawn` puts them. Coordinates are
/// authoritative; the zone is persisted alongside (see `set_bind_point`) so a
/// future multi-zone world can refuse or route a cross-zone respawn. A character
/// with no bind has `None` and respawns at the starter spawn instead.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BindPoint {
    pub pos: (f32, f32, f32),
}

/// Loaded snapshot of the persistent fields the world server cares about
/// at character spawn. Track 6 promoted resources + stats + xp to load-time
/// (server is authoritative on these now); inventory / equipment land later.
#[derive(Debug, Clone)]
pub struct CharacterSpawn {
    pub char_id: i64,
    pub account_id: i64,
    pub name: String,
    pub race: String,
    pub class: String,
    pub level: i32,
    pub xp: i32,
    pub xp_to_next: i32,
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
    pub hp: f32,
    pub mp: f32,
    pub stamina: f32,
    pub coins: Coins,
    /// Per-character bank wallet (Banker NPC, slice 1) — zero-weight coin
    /// storage at the Banker. Seeded from the `bank_*` columns.
    pub bank_coins: Coins,
    pub zone: Option<String>,
    pub pos: (f32, f32, f32),
    pub yaw: f32,
    /// Server-authoritative bind point (respawn location). `None` means the
    /// character has never bound, and respawn falls back to the starter spawn.
    /// Coordinates and zone travel together: a bind is only meaningful with both.
    pub bind: Option<BindPoint>,
    /// Food and water: seconds of fullness left (`world/hunger.rs`).
    pub hunger: f32,
    pub thirst: f32,
    /// The alignment score the server holds; None until the server has
    /// seeded it (migration 0016's `alignment_seeded`), after which the
    /// first checkpoint writes the class's starting score.
    pub alignment: Option<f32>,
    /// Faction standings by faction id (`character_factions`); a faction with
    /// no row sits at its starting value (`world/factions.rs`).
    pub factions: Vec<(String, f32)>,
    /// Quest ids this character has already turned in (quests pay once, ever).
    /// Loaded into `PerConnection.completed_quests`; the tick loop consults it
    /// before granting a `CompleteQuest` reward.
    pub completed_quests: Vec<String>,
    /// Accepted-but-not-completed quests with per-objective progress counts
    /// (PD_W0024, `active_quests` table). Loaded into
    /// `PerConnection.active_quests` and fanned to the client as
    /// `QuestSnapshot` on EnterWorld — the persistent quest journal.
    pub active_quests: Vec<(String, Vec<i32>)>,
}

#[derive(FromRow)]
struct SpawnRow {
    hunger: f32,
    thirst: f32,
    alignment_score: f32,
    alignment_seeded: i32,
    id: i64,
    account_id: i64,
    name: String,
    race: String,
    class: String,
    level: i32,
    xp: i32,
    base_strength: i32,
    base_dexterity: i32,
    base_agility: i32,
    base_intelligence: i32,
    base_wisdom: i32,
    base_charisma: i32,
    base_constitution: i32,
    base_max_hp: f32,
    base_max_mp: f32,
    base_max_stamina: f32,
    hp: f32,
    mp: f32,
    stamina: f32,
    platinum: i64,
    gold: i64,
    silver: i64,
    copper: i64,
    bank_platinum: i64,
    bank_gold: i64,
    bank_silver: i64,
    bank_copper: i64,
    zone: Option<String>,
    pos_x: Option<f32>,
    pos_y: Option<f32>,
    pos_z: Option<f32>,
    yaw: Option<f32>,
    bind_x: Option<f32>,
    bind_y: Option<f32>,
    bind_z: Option<f32>,
}

pub async fn load_character(pool: &SqlitePool, char_id: i64) -> DbResult<CharacterSpawn> {
    let row: Option<SpawnRow> = sqlx::query_as(
        "SELECT id, account_id, name, race, class, level, xp,
                base_strength, base_dexterity, base_agility,
                base_intelligence, base_wisdom, base_charisma,
                base_constitution,
                base_max_hp, base_max_mp, base_max_stamina,
                hp, mp, stamina, platinum, gold, silver, copper,
                bank_platinum, bank_gold, bank_silver, bank_copper,
                zone, pos_x, pos_y, pos_z, yaw,
                bind_x, bind_y, bind_z,
                hunger, thirst,
                CAST(alignment_score AS REAL) AS alignment_score, alignment_seeded
         FROM characters
         WHERE id = ?1 AND deleted_at IS NULL",
    )
    .bind(char_id)
    .fetch_optional(pool)
    .await?;
    let row = row.ok_or(DbError::NotFound)?;

    // Track 6 sub-task 2: always recompute stats + max resources from
    // race/class/level via `char_data`. The DB columns capture
    // intrinsic-stat-redistribution + gear-bonus persistence in a
    // future feature; until then they're write-only at create_character
    // time and the formula is the source of truth. This silently
    // upgrades any pre-sub-task-2 character row (created with schema
    // defaults of stat=10, max_hp=100) on next login. Current hp/mp/
    // stamina are clamped against the freshly-computed max.
    //
    // The same recompute reconciles the XP curve. Older saves can hold a level
    // above MAX_LEVEL (early builds let a char climb past 60) and an xp_to_next
    // from the previous 1.5x curve — often the i32::MAX-saturated band. Clamp the
    // level, take the band from `computed`, and clamp stored xp into it, so the
    // band, stats, and death-penalty math all use the live cubic curve from the
    // first tick instead of self-healing only after the first XP event (where a
    // death-before-award would otherwise charge 5% of a multi-billion stale band).
    let level = row.level.clamp(1, crate::world::skills::MAX_LEVEL);
    let computed = crate::char_data::compute(&row.race, &row.class, level);
    let xp = row.xp.clamp(0, computed.xp_to_next);
    let _ = (
        row.base_strength,
        row.base_dexterity,
        row.base_agility,
        row.base_intelligence,
        row.base_wisdom,
        row.base_charisma,
        row.base_constitution,
        row.base_max_hp,
        row.base_max_mp,
        row.base_max_stamina,
    );

    // Quest completions (server-authoritative rewards): loaded with the
    // character so the world loop can reject a repeat turn-in without a query.
    let completed_quests: Vec<String> =
        sqlx::query_scalar("SELECT quest_id FROM completed_quests WHERE char_id = ?1")
            .bind(char_id)
            .fetch_all(pool)
            .await?;

    // Active quest journal (PD_W0024): progress is a JSON array of counts.
    // A malformed row decodes to an empty vector, which `objectives_met`
    // treats as NOT met — corruption can only under-credit, never unlock a
    // free turn-in.
    let active_rows: Vec<(String, String)> =
        sqlx::query_as("SELECT quest_id, progress FROM active_quests WHERE char_id = ?1")
            .bind(char_id)
            .fetch_all(pool)
            .await?;
    let active_quests: Vec<(String, Vec<i32>)> = active_rows
        .into_iter()
        .map(|(quest_id, json)| {
            let progress: Vec<i32> = serde_json::from_str(&json).unwrap_or_else(|e| {
                tracing::warn!(char_id, quest_id = %quest_id, error = %e,
                    "malformed active_quests.progress; resetting to empty");
                Vec::new()
            });
            (quest_id, progress)
        })
        .collect();

    let factions = load_factions(pool, char_id).await?;

    Ok(CharacterSpawn {
        char_id: row.id,
        account_id: row.account_id,
        name: row.name,
        race: row.race,
        class: row.class,
        level,
        xp,
        xp_to_next: computed.xp_to_next,
        strength: computed.stats.strength,
        dexterity: computed.stats.dexterity,
        agility: computed.stats.agility,
        intelligence: computed.stats.intelligence,
        wisdom: computed.stats.wisdom,
        charisma: computed.stats.charisma,
        constitution: computed.stats.constitution,
        max_hp: computed.max_hp,
        max_mp: computed.max_mp,
        max_stamina: computed.max_stamina,
        hunger: row.hunger,
        thirst: row.thirst,
        alignment: if row.alignment_seeded != 0 {
            Some(row.alignment_score)
        } else {
            None
        },
        factions,
        hp: row.hp.min(computed.max_hp),
        mp: row.mp.min(computed.max_mp),
        stamina: row.stamina.min(computed.max_stamina),
        coins: Coins {
            platinum: row.platinum,
            gold: row.gold,
            silver: row.silver,
            copper: row.copper,
        },
        bank_coins: Coins {
            platinum: row.bank_platinum,
            gold: row.bank_gold,
            silver: row.bank_silver,
            copper: row.bank_copper,
        },
        zone: row.zone,
        // A character that has never been saved (created and not yet in the
        // world) has no position and enters at the starter spawn, where it
        // was bound at birth.
        pos: match (row.pos_x, row.pos_z) {
            (None, None) => {
                let s = crate::world::STARTER_SPAWN;
                (s.x, s.y, s.z)
            }
            _ => (
                row.pos_x.unwrap_or(0.0),
                row.pos_y.unwrap_or(0.0),
                row.pos_z.unwrap_or(0.0),
            ),
        },
        yaw: row.yaw.unwrap_or(0.0),
        // A bind counts only when all three coordinates are present. A partial
        // row (somehow) reads as unbound rather than teleporting the player to a
        // half-origin position.
        bind: match (row.bind_x, row.bind_y, row.bind_z) {
            (Some(x), Some(y), Some(z)) => Some(BindPoint { pos: (x, y, z) }),
            _ => None,
        },
        completed_quests,
        active_quests,
    })
}

/// Upsert one active quest's objective progress (PD_W0024). Written
/// per-mutation (accept = zeros, each counted kill) rather than on the 60s
/// checkpoint — quest kills are rare, and immediate writes mean neither a
/// crash nor the disconnect flush can lose counted progress.
pub async fn save_quest_progress(
    pool: &SqlitePool,
    char_id: i64,
    quest_id: &str,
    progress: &[i32],
) -> DbResult<()> {
    let json = serde_json::to_string(progress).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    sqlx::query(
        "INSERT INTO active_quests (char_id, quest_id, progress) VALUES (?1, ?2, ?3)
         ON CONFLICT (char_id, quest_id) DO UPDATE SET progress = excluded.progress",
    )
    .bind(char_id)
    .bind(quest_id)
    .bind(json)
    .execute(pool)
    .await?;
    Ok(())
}

/// Drop one active quest row (abandon, or turn-in — the finished quest's
/// permanent record is `completed_quests`, not this table). Idempotent.
pub async fn delete_active_quest(pool: &SqlitePool, char_id: i64, quest_id: &str) -> DbResult<()> {
    sqlx::query("DELETE FROM active_quests WHERE char_id = ?1 AND quest_id = ?2")
        .bind(char_id)
        .bind(quest_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// A character's experience as it stands after an XP change: written inside
/// the transaction that records WHY it changed (a death's corpse, a quest
/// turn-in, a resurrection), so the record and the XP can never come apart.
/// Left to the 60 s checkpoint, a crash kept the record and lost the XP move:
/// a death's loss came back while its corpse still held the refundable amount
/// (dying gained XP), and a turned-in quest lost its reward for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XpProgress {
    pub xp: i32,
    pub xp_to_next: i32,
    pub level: i32,
}

async fn write_xp_progress(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    char_id: i64,
    progress: XpProgress,
) -> DbResult<()> {
    sqlx::query("UPDATE characters SET xp = ?1, xp_to_next = ?2, level = ?3 WHERE id = ?4")
        .bind(progress.xp)
        .bind(progress.xp_to_next)
        .bind(progress.level)
        .bind(char_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Record a quest turn-in (server-authoritative quest rewards) together with
/// the reward's XP, in one transaction. Idempotent — the (char_id, quest_id)
/// primary key makes a repeat insert a no-op, and the world loop checks the
/// in-memory set before awarding anyway. Persisted BEFORE the XP is granted in
/// memory so a crash can't leave a paid-but-unrecorded quest that a relog
/// could turn in again, and WITH the XP so a crash can't leave a recorded
/// quest whose reward was never saved.
pub async fn record_quest_completion(
    pool: &SqlitePool,
    char_id: i64,
    quest_id: &str,
    progress: XpProgress,
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT OR IGNORE INTO completed_quests (char_id, quest_id) VALUES (?1, ?2)")
        .bind(char_id)
        .bind(quest_id)
        .execute(&mut *tx)
        .await?;
    write_xp_progress(&mut tx, char_id, progress).await?;
    tx.commit().await?;
    Ok(())
}

/// Periodic position checkpoint. Track 6 split the resources path into its
/// own `checkpoint_resources` since the server now mutates HP/MP/Stamina
/// on every regen tick — checkpointing them separately keeps the position
/// path cheap (single-row UPDATE).
/// Persist a character's bind point (where `Respawn` sends them). Written
/// immediately when the player binds rather than riding the 60 s checkpoint:
/// binding is a deliberate, rare act, and losing it to a crash
/// would send the player somewhere they explicitly chose not to be.
pub async fn set_bind_point(
    pool: &SqlitePool,
    char_id: i64,
    zone: Option<&str>,
    pos: (f32, f32, f32),
) -> DbResult<()> {
    sqlx::query(
        "UPDATE characters
         SET bind_zone = ?1, bind_x = ?2, bind_y = ?3, bind_z = ?4
         WHERE id = ?5 AND deleted_at IS NULL",
    )
    .bind(zone)
    .bind(pos.0)
    .bind(pos.1)
    .bind(pos.2)
    .bind(char_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn checkpoint_position(
    pool: &SqlitePool,
    char_id: i64,
    zone: Option<&str>,
    pos: (f32, f32, f32),
    yaw: f32,
) -> DbResult<()> {
    sqlx::query(
        "UPDATE characters
         SET zone = ?1, pos_x = ?2, pos_y = ?3, pos_z = ?4, yaw = ?5,
             last_played_at = CURRENT_TIMESTAMP
         WHERE id = ?6 AND deleted_at IS NULL",
    )
    .bind(zone)
    .bind(pos.0)
    .bind(pos.1)
    .bind(pos.2)
    .bind(yaw)
    .bind(char_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Test-only: directly set a character's world position in the DB. Used by
/// AOI integration tests to place characters in specific grid cells before
/// connecting, so the world server loads the overridden position at spawn.
pub async fn set_character_position(
    pool: &SqlitePool,
    char_id: i64,
    x: f64,
    y: f64,
    z: f64,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE characters SET pos_x = ?1, pos_y = ?2, pos_z = ?3 WHERE id = ?4")
        .bind(x)
        .bind(y)
        .bind(z)
        .bind(char_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Track 6 periodic checkpoint for the resources the server now owns:
/// current HP/MP/Stamina + accumulated XP. Called alongside
/// `checkpoint_position` on the 60 s cadence and on disconnect so a power
/// loss only rolls back ~60 s of regen / kill credit.
pub async fn checkpoint_resources(
    pool: &SqlitePool,
    char_id: i64,
    hp: f32,
    mp: f32,
    stamina: f32,
    xp: i32,
    xp_to_next: i32,
    level: i32,
    hunger: f32,
    thirst: f32,
    alignment: f32,
) -> DbResult<()> {
    sqlx::query(
        "UPDATE characters
         SET hp = ?1, mp = ?2, stamina = ?3, xp = ?4, xp_to_next = ?5,
             hunger = ?8, thirst = ?9, alignment_score = ?10, alignment_seeded = 1,
             level = ?6
         WHERE id = ?7 AND deleted_at IS NULL",
    )
    .bind(hp)
    .bind(mp)
    .bind(stamina)
    .bind(xp)
    .bind(xp_to_next)
    .bind(level)
    .bind(char_id)
    .bind(hunger)
    .bind(thirst)
    .bind(alignment)
    .execute(pool)
    .await?;
    Ok(())
}

/// Track 13.1 — one row of `character_items`. `location` distinguishes
/// `'base'` (Track 13.1, base inventory slots) from `'bag_<i>'`
/// (Track 13.2) and `'equip'` (Track 13.3). For 13.1 only `'base'` is
/// written; the wider semantics live in app code and the table is
/// intentionally loose so future locations don't need another
/// migration.
#[derive(Debug, Clone, FromRow)]
pub struct InventoryRow {
    pub location: String,
    pub slot: i32,
    pub item_path: String,
    pub count: i32,
}

/// Load every inventory row for a character. Returns an empty Vec for
/// freshly-created characters (which never wrote any rows). Callers
/// project this into the in-memory `PlayerInventory` shape.
pub async fn load_inventory(pool: &SqlitePool, char_id: i64) -> DbResult<Vec<InventoryRow>> {
    let rows: Vec<InventoryRow> = sqlx::query_as(
        "SELECT location, slot, item_path, count
         FROM character_items
         WHERE char_id = ?1
         ORDER BY location, slot",
    )
    .bind(char_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Persist the full inventory snapshot for `char_id`. Atomic delete +
/// insert pattern — simpler than diffing in-memory state against the
/// DB and the row count per character is tiny (≤ 8 base + a few bags
/// in the worst case). The whole thing runs inside a transaction so a
/// crash partway through leaves the DB consistent.
pub async fn save_inventory(
    pool: &SqlitePool,
    char_id: i64,
    rows: &[InventoryRow],
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM character_items WHERE char_id = ?1")
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    for row in rows {
        sqlx::query(
            "INSERT INTO character_items (char_id, location, slot, item_path, count)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(char_id)
        .bind(&row.location)
        .bind(row.slot)
        .bind(&row.item_path)
        .bind(row.count)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

// ── Corpses (corpse / resurrection epic, Slice 1) ─────────────────────────────

/// A corpse loaded from the DB at boot. Plain data; `world::tick` maps it into
/// the in-memory `world::corpses::Corpse`.
#[derive(Debug, Clone)]
pub struct CorpseRow {
    pub corpse_id: i64,
    pub char_id: i64,
    pub owner_name: String,
    pub zone: String,
    pub pos: (f32, f32, f32),
    pub coins: protocol::world::Coins,
    /// (item_path, count, the equipment slot it was worn in or None).
    pub items: Vec<(String, u32, Option<u8>)>,
    pub lost_xp: i32,
    pub resurrected: bool,
}

#[derive(FromRow)]
struct CorpseHeaderRow {
    corpse_id: i64,
    char_id: i64,
    owner_name: String,
    zone: String,
    pos_x: f64,
    pos_y: f64,
    pos_z: f64,
    platinum: i64,
    gold: i64,
    silver: i64,
    copper: i64,
    lost_xp: i64,
    resurrected: i64,
}

/// Persist a corpse + its item stacks atomically. Called BEFORE the player's
/// live inventory is cleared, so a crash between this commit and the clear
/// leaves the gear on the corpse (recoverable) rather than vaporizing it.
/// `corpse_id` is the minted EntityId (loot-bag id partition); `items` are
/// flat (item_path, count, worn slot) stacks, the slot `None` for anything
/// that was carried (`PlayerInventory::corpse_stacks`). `owner_progress` is the
/// owner's XP after the death penalty, written with the corpse that records
/// the loss (`lost_xp`), so the two cannot disagree after a crash.
#[allow(clippy::too_many_arguments)] // one corpse row's fields, written together
pub async fn save_corpse(
    pool: &SqlitePool,
    corpse_id: i64,
    char_id: i64,
    owner_name: &str,
    zone: &str,
    pos: (f32, f32, f32),
    coins: protocol::world::Coins,
    items: &[(String, u32, Option<u8>)],
    lost_xp: i32,
    strip_owner: bool,
    owner_progress: Option<XpProgress>,
    events: &[ItemEventRow],
) -> DbResult<()> {
    let created_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut tx = pool.begin().await?;
    // `resurrected` defaults to 0 in the schema — a fresh corpse is never rezzed.
    sqlx::query(
        "INSERT INTO corpses
           (corpse_id, char_id, owner_name, zone, pos_x, pos_y, pos_z,
            platinum, gold, silver, copper, created_at, lost_xp)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
    )
    .bind(corpse_id)
    .bind(char_id)
    .bind(owner_name)
    .bind(zone)
    .bind(pos.0 as f64)
    .bind(pos.1 as f64)
    .bind(pos.2 as f64)
    .bind(coins.platinum)
    .bind(coins.gold)
    .bind(coins.silver)
    .bind(coins.copper)
    .bind(created_at)
    .bind(lost_xp as i64)
    .execute(&mut *tx)
    .await?;
    for (slot, (item_path, count, worn)) in items.iter().enumerate() {
        sqlx::query(
            "INSERT INTO corpse_items (corpse_id, slot, item_path, count, equip_slot)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(corpse_id)
        .bind(slot as i64)
        .bind(item_path)
        .bind(*count as i64)
        .bind(worn.map(|s| s as i64))
        .execute(&mut *tx)
        .await?;
    }
    // Strip the owner INSIDE the same transaction that creates the corpse.
    // These are two halves of one movement: the gear and coin are leaving the
    // player and arriving on the body. Done as separate writes, a crash landing
    // between them leaves the corpse holding everything while the player still
    // has it too — a straight duplication, and of coin specifically, which is
    // the worst thing to duplicate. Now it is all-or-nothing: either the corpse
    // exists and the player is empty, or neither happened and the death can be
    // retried.
    if strip_owner {
        sqlx::query("DELETE FROM character_items WHERE char_id = ?1")
            .bind(char_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE characters SET platinum = 0, gold = 0, silver = 0, copper = 0
             WHERE id = ?1",
        )
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    }
    if let Some(progress) = owner_progress {
        write_xp_progress(&mut tx, char_id, progress).await?;
    }
    // The owner's queued ledger rows and the death rows the caller added to
    // them, committed with the strip they describe.
    write_item_events(&mut tx, events).await?;
    tx.commit().await?;
    Ok(())
}

/// Load every corpse (+ its items) from the DB. Called ONCE at server boot,
/// before any login is accepted, so a corpse is always in memory before its
/// owner could log in and loot it.
pub async fn load_corpses(pool: &SqlitePool) -> DbResult<Vec<CorpseRow>> {
    let headers: Vec<CorpseHeaderRow> = sqlx::query_as(
        "SELECT corpse_id, char_id, owner_name, zone, pos_x, pos_y, pos_z,
                platinum, gold, silver, copper, lost_xp, resurrected
         FROM corpses",
    )
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        let items: Vec<(String, i64, Option<i64>)> = sqlx::query_as(
            "SELECT item_path, count, equip_slot FROM corpse_items WHERE corpse_id = ?1 ORDER BY slot",
        )
        .bind(h.corpse_id)
        .fetch_all(pool)
        .await?;
        out.push(CorpseRow {
            corpse_id: h.corpse_id,
            char_id: h.char_id,
            owner_name: h.owner_name,
            zone: h.zone,
            pos: (h.pos_x as f32, h.pos_y as f32, h.pos_z as f32),
            coins: protocol::world::Coins {
                platinum: h.platinum,
                gold: h.gold,
                silver: h.silver,
                copper: h.copper,
            },
            // A slot outside the paperdoll (a corrupted row) reads as carried.
            items: items
                .into_iter()
                .map(|(p, n, w)| (p, n as u32, w.and_then(|s| u8::try_from(s).ok())))
                .collect(),
            lost_xp: h.lost_xp as i32,
            resurrected: h.resurrected != 0,
        });
    }
    Ok(out)
}

/// Delete a corpse + its items (decay, or fully-looted in Slice 2). Explicit
/// two-table delete so it works regardless of the FK-cascade pragma.
pub async fn delete_corpse(pool: &SqlitePool, corpse_id: i64) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM corpse_items WHERE corpse_id = ?1")
        .bind(corpse_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM corpses WHERE corpse_id = ?1")
        .bind(corpse_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Mark a corpse resurrected (corpse / resurrection Slice 3) so it can't be
/// rezzed twice for free XP, and write the owner's XP after the refund in the
/// same transaction: a flag saved without its refund would spend the
/// resurrection and lose the XP to a crash.
pub async fn set_corpse_resurrected(
    pool: &SqlitePool,
    corpse_id: i64,
    owner_char_id: i64,
    owner_progress: XpProgress,
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE corpses SET resurrected = 1 WHERE corpse_id = ?1")
        .bind(corpse_id)
        .execute(&mut *tx)
        .await?;
    write_xp_progress(&mut tx, owner_char_id, owner_progress).await?;
    tx.commit().await?;
    Ok(())
}

/// Corpse / resurrection Slice 2 — persist ONE corpse-loot action ATOMICALLY:
/// the looter's full inventory + wallet AND the corpse itself, all in a single
/// transaction. Corpses are DB-backed (unlike transient loot bags), so without
/// this a crash between an inventory save and a corpse change could dupe the item
/// (in both) or lose it. When `delete_corpse` is true (the corpse was looted
/// fully empty) the body is DELETED inside this same tx — folding the delete in
/// (rather than a separate `delete_corpse` call) is what makes it crash-safe: the
/// body can never be removed while the matching inventory write is rolled back.
/// Otherwise the corpse's shrunk items + coins are rewritten and the row stays.
#[allow(clippy::too_many_arguments)]
pub async fn apply_corpse_loot(
    pool: &SqlitePool,
    char_id: i64,
    inv_rows: &[InventoryRow],
    looter_coins: protocol::world::Coins,
    corpse_id: i64,
    corpse_items: &[(String, u32, Option<u8>)],
    corpse_coins: protocol::world::Coins,
    delete_corpse: bool,
    events: &[ItemEventRow],
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    // Looter inventory — full DELETE + reINSERT (same shape as save_inventory).
    sqlx::query("DELETE FROM character_items WHERE char_id = ?1")
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    for row in inv_rows {
        sqlx::query(
            "INSERT INTO character_items (char_id, location, slot, item_path, count)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(char_id)
        .bind(&row.location)
        .bind(row.slot)
        .bind(&row.item_path)
        .bind(row.count)
        .execute(&mut *tx)
        .await?;
    }
    // Looter wallet (corpse coins credited back to the owner).
    sqlx::query(
        "UPDATE characters SET platinum = ?1, gold = ?2, silver = ?3, copper = ?4 WHERE id = ?5",
    )
    .bind(looter_coins.platinum)
    .bind(looter_coins.gold)
    .bind(looter_coins.silver)
    .bind(looter_coins.copper)
    .bind(char_id)
    .execute(&mut *tx)
    .await?;
    // Corpse — clear its items, then either DELETE the body (looted fully empty)
    // or rewrite its shrunk items + coins. Both happen in THIS tx so the corpse
    // change commits together with the inventory write, never half-applied.
    sqlx::query("DELETE FROM corpse_items WHERE corpse_id = ?1")
        .bind(corpse_id)
        .execute(&mut *tx)
        .await?;
    if delete_corpse {
        sqlx::query("DELETE FROM corpses WHERE corpse_id = ?1")
            .bind(corpse_id)
            .execute(&mut *tx)
            .await?;
    } else {
        for (slot, (item_path, count, worn)) in corpse_items.iter().enumerate() {
            sqlx::query(
                "INSERT INTO corpse_items (corpse_id, slot, item_path, count, equip_slot)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(corpse_id)
            .bind(slot as i64)
            .bind(item_path)
            .bind(*count as i64)
            .bind(worn.map(|s| s as i64))
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE corpses SET platinum = ?1, gold = ?2, silver = ?3, copper = ?4 WHERE corpse_id = ?5")
            .bind(corpse_coins.platinum)
            .bind(corpse_coins.gold)
            .bind(corpse_coins.silver)
            .bind(corpse_coins.copper)
            .bind(corpse_id)
            .execute(&mut *tx)
            .await?;
    }
    // The looter's queued ledger rows (the corpse loot rows among them),
    // committed with the inventory they describe.
    write_item_events(&mut tx, events).await?;
    tx.commit().await?;
    Ok(())
}

/// Banker slice 2 — one stack in an item vault. The table it came from
/// (bank_items vs account_bank_items) is the store. `bag_slot` is -1 for one
/// of the vault's own slots (`slot` is then the vault slot), or the vault
/// slot of a banked bag (`slot` is then the inner slot of that bag): migration
/// 0020, the vault's analogue of `character_items.location`.
#[derive(Debug, Clone, FromRow)]
pub struct BankItemRow {
    pub bag_slot: i32,
    pub slot: i32,
    pub item_path: String,
    pub count: i32,
}

/// Load the per-character bank vault rows (char-keyed). Empty for a
/// character that has never banked an item.
pub async fn load_bank_items(pool: &SqlitePool, char_id: i64) -> DbResult<Vec<BankItemRow>> {
    let rows: Vec<BankItemRow> = sqlx::query_as(
        "SELECT bag_slot, slot, item_path, count FROM bank_items
         WHERE char_id = ?1 ORDER BY bag_slot, slot",
    )
    .bind(char_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Persist the per-character bank vault (atomic DELETE + INSERT, like
/// `save_inventory`). Gated on `bank_items_dirty`.
pub async fn save_bank_items(
    pool: &SqlitePool,
    char_id: i64,
    rows: &[BankItemRow],
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM bank_items WHERE char_id = ?1")
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    for row in rows {
        sqlx::query(
            "INSERT INTO bank_items (char_id, bag_slot, slot, item_path, count)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(char_id)
        .bind(row.bag_slot)
        .bind(row.slot)
        .bind(&row.item_path)
        .bind(row.count)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Load the account-shared bank vault rows (ACCOUNT-keyed — shared across
/// all of the account's characters).
pub async fn load_account_bank_items(
    pool: &SqlitePool,
    account_id: i64,
) -> DbResult<Vec<BankItemRow>> {
    let rows: Vec<BankItemRow> = sqlx::query_as(
        "SELECT bag_slot, slot, item_path, count FROM account_bank_items
         WHERE account_id = ?1 ORDER BY bag_slot, slot",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Persist the account-shared bank vault (atomic DELETE + INSERT, keyed on
/// account_id — never char_id).
pub async fn save_account_bank_items(
    pool: &SqlitePool,
    account_id: i64,
    rows: &[BankItemRow],
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM account_bank_items WHERE account_id = ?1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    for row in rows {
        sqlx::query(
            "INSERT INTO account_bank_items (account_id, bag_slot, slot, item_path, count)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(account_id)
        .bind(row.bag_slot)
        .bind(row.slot)
        .bind(&row.item_path)
        .bind(row.count)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Persist every mutable item and coin store for one connection in a **single
/// transaction**. Pass `Some` for each store that is dirty; `None` leaves that
/// table untouched.
///
/// Why this exists: each store used to be written by its own function, each
/// opening its own transaction, with an `.await` between them. But an item
/// never simply changes — it *moves* between two stores, and every such move
/// spans two tables:
///
/// | Action              | Stores touched                    |
/// |---------------------|-----------------------------------|
/// | Bank item deposit   | `character_items` + `bank_items`  |
/// | Bank coin deposit   | `characters` wallet + bank columns|
/// | Vendor buy / sell   | `character_items` + wallet        |
///
/// So a crash landing between the two commits either **loses** the item (gone
/// from inventory, never arrived in the vault) or **duplicates** it (in the
/// vault and still in inventory). A duplication bug is worse than a loss:
/// losses get reported, dupes get exploited quietly.
///
/// Writing all of them under one transaction makes every transfer atomic no
/// matter which pair of stores it spans, without having to enumerate the pairs.
/// Same reasoning as `apply_corpse_loot`, which folded the corpse delete into
/// the looter's inventory write for exactly this reason.
#[allow(clippy::too_many_arguments)]
pub async fn save_stores_atomic(
    pool: &SqlitePool,
    char_id: i64,
    account_id: i64,
    inventory: Option<&[InventoryRow]>,
    coins: Option<Coins>,
    bank_coins: Option<Coins>,
    bank_items: Option<&[BankItemRow]>,
    account_bank_items: Option<&[BankItemRow]>,
    events: &[ItemEventRow],
) -> DbResult<()> {
    let mut tx = pool.begin().await?;

    if let Some(rows) = inventory {
        sqlx::query("DELETE FROM character_items WHERE char_id = ?1")
            .bind(char_id)
            .execute(&mut *tx)
            .await?;
        for row in rows {
            sqlx::query(
                "INSERT INTO character_items (char_id, location, slot, item_path, count)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(char_id)
            .bind(&row.location)
            .bind(row.slot)
            .bind(&row.item_path)
            .bind(row.count)
            .execute(&mut *tx)
            .await?;
        }
    }

    if let Some(c) = coins {
        sqlx::query(
            "UPDATE characters SET platinum = ?1, gold = ?2, silver = ?3, copper = ?4
             WHERE id = ?5",
        )
        .bind(c.platinum)
        .bind(c.gold)
        .bind(c.silver)
        .bind(c.copper)
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    }

    if let Some(b) = bank_coins {
        sqlx::query(
            "UPDATE characters SET bank_platinum = ?1, bank_gold = ?2,
                    bank_silver = ?3, bank_copper = ?4
             WHERE id = ?5",
        )
        .bind(b.platinum)
        .bind(b.gold)
        .bind(b.silver)
        .bind(b.copper)
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    }

    if let Some(rows) = bank_items {
        sqlx::query("DELETE FROM bank_items WHERE char_id = ?1")
            .bind(char_id)
            .execute(&mut *tx)
            .await?;
        for row in rows {
            sqlx::query(
                "INSERT INTO bank_items (char_id, bag_slot, slot, item_path, count)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(char_id)
            .bind(row.bag_slot)
            .bind(row.slot)
            .bind(&row.item_path)
            .bind(row.count)
            .execute(&mut *tx)
            .await?;
        }
    }

    if let Some(rows) = account_bank_items {
        sqlx::query("DELETE FROM account_bank_items WHERE account_id = ?1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        for row in rows {
            sqlx::query(
                "INSERT INTO account_bank_items (account_id, bag_slot, slot, item_path, count)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(account_id)
            .bind(row.bag_slot)
            .bind(row.slot)
            .bind(&row.item_path)
            .bind(row.count)
            .execute(&mut *tx)
            .await?;
        }
    }

    // The ledger rows queued since the last flush, committed with the stores
    // they describe (world/ledger.rs).
    write_item_events(&mut tx, events).await?;

    tx.commit().await?;
    Ok(())
}

/// Persist the four-tier wallet. Called from the checkpoint sweep +
/// disconnect flush whenever `coins_dirty` is set — without this the
/// in-session wallet (vendor buys/sells, dev grants) silently resets
/// to the stale DB row on next login.
pub async fn save_coins(pool: &SqlitePool, char_id: i64, coins: Coins) -> DbResult<()> {
    sqlx::query(
        "UPDATE characters SET platinum = ?1, gold = ?2, silver = ?3, copper = ?4
         WHERE id = ?5",
    )
    .bind(coins.platinum)
    .bind(coins.gold)
    .bind(coins.silver)
    .bind(coins.copper)
    .bind(char_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Persist the per-character bank wallet (Banker NPC, slice 1). Mirror of
/// `save_coins`; gated on `bank_dirty` in the checkpoint sweep + disconnect
/// flush so deposits / withdrawals / exchanges survive logout.
pub async fn save_bank(pool: &SqlitePool, char_id: i64, bank: Coins) -> DbResult<()> {
    sqlx::query(
        "UPDATE characters SET bank_platinum = ?1, bank_gold = ?2,
                bank_silver = ?3, bank_copper = ?4
         WHERE id = ?5",
    )
    .bind(bank.platinum)
    .bind(bank.gold)
    .bind(bank.silver)
    .bind(bank.copper)
    .bind(char_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Track 18.1 — one row of `character_skills`. `kind` is one of
/// `'weapon'`, `'armor'`, `'casting'`; `key` is the GDScript skill key
/// (e.g. `'1h_slashing'`, `'cloth'`, `'evocation'`).
#[derive(Debug, Clone, FromRow)]
pub struct SkillRow {
    pub kind: String,
    pub key: String,
    pub score: i32,
}

/// The server-held spell bar (client-authority audit fix 5, migration 0015):
/// the character's filled gems as (gem, spell name), and whether the server has
/// ever held a bar for it (the one-time seed from the player's own copy).
pub async fn load_spell_gems(
    pool: &SqlitePool,
    char_id: i64,
) -> DbResult<(Vec<(i32, String)>, bool)> {
    let rows: Vec<(i32, String)> = sqlx::query_as(
        "SELECT gem, spell_name FROM character_spell_gems WHERE char_id = ?1 ORDER BY gem",
    )
    .bind(char_id)
    .fetch_all(pool)
    .await?;
    let seeded: i64 = sqlx::query_scalar("SELECT spell_gems_seeded FROM characters WHERE id = ?1")
        .bind(char_id)
        .fetch_optional(pool)
        .await?
        .unwrap_or(0);
    Ok((rows, seeded != 0))
}

/// Replace the character's spell bar and record that the server now holds it.
/// One transaction: the bar is never half written.
pub async fn save_spell_gems(
    pool: &SqlitePool,
    char_id: i64,
    gems: &[(i32, String)],
    seeded: bool,
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM character_spell_gems WHERE char_id = ?1")
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    for (gem, name) in gems {
        sqlx::query(
            "INSERT INTO character_spell_gems (char_id, gem, spell_name) VALUES (?1, ?2, ?3)",
        )
        .bind(char_id)
        .bind(gem)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE characters SET spell_gems_seeded = ?1 WHERE id = ?2")
        .bind(seeded as i64)
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// When the character last left the world, unix seconds (NO RENT items,
/// migration 0015); `None` until it first does.
pub async fn load_logged_out_at(pool: &SqlitePool, char_id: i64) -> DbResult<Option<i64>> {
    let at: Option<i64> = sqlx::query_scalar("SELECT logged_out_at FROM characters WHERE id = ?1")
        .bind(char_id)
        .fetch_optional(pool)
        .await?
        .flatten();
    Ok(at)
}

/// Stamp the moment a character leaves the world.
pub async fn set_logged_out_at(pool: &SqlitePool, char_id: i64, at: i64) -> DbResult<()> {
    sqlx::query("UPDATE characters SET logged_out_at = ?1 WHERE id = ?2")
        .bind(at)
        .bind(char_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn load_skills(pool: &SqlitePool, char_id: i64) -> DbResult<Vec<SkillRow>> {
    let rows: Vec<SkillRow> = sqlx::query_as(
        "SELECT kind, key, score
         FROM character_skills
         WHERE char_id = ?1
         ORDER BY kind, key",
    )
    .bind(char_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Persist all three score maps for `char_id`. Atomic delete + insert
/// (same shape as `save_inventory`); ≤ 21 rows per character so
/// rewriting the whole set is cheap. Called from the same checkpoint
/// + disconnect cadence the inventory uses.
pub async fn save_skills(pool: &SqlitePool, char_id: i64, rows: &[SkillRow]) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM character_skills WHERE char_id = ?1")
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    for row in rows {
        sqlx::query(
            "INSERT INTO character_skills (char_id, kind, key, score)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(char_id)
        .bind(&row.kind)
        .bind(&row.key)
        .bind(row.score)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Faction standings (migration 0016): one row per faction the character has
/// moved standing with. Read with the character; a faction with no row sits
/// at its starting value for the character's race and class.
pub async fn load_factions(pool: &SqlitePool, char_id: i64) -> DbResult<Vec<(String, f32)>> {
    let rows: Vec<(String, f32)> = sqlx::query_as(
        "SELECT faction_id, standing
         FROM character_factions
         WHERE char_id = ?1
         ORDER BY faction_id",
    )
    .bind(char_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Persist every standing for `char_id`: atomic delete + insert, the
/// `save_skills` shape (a handful of rows per character). Called on the same
/// checkpoint + disconnect cadence.
pub async fn save_factions(
    pool: &SqlitePool,
    char_id: i64,
    rows: &[(String, f32)],
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM character_factions WHERE char_id = ?1")
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
    for (faction_id, standing) in rows {
        sqlx::query(
            "INSERT INTO character_factions (char_id, faction_id, standing)
             VALUES (?1, ?2, ?3)",
        )
        .bind(char_id)
        .bind(faction_id)
        .bind(standing)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// PD_W0028 — the trade commit: BOTH characters' inventories and wallets in
/// ONE transaction. A trade is the sharpest two-connection transfer in the
/// game: writing the parties separately (or leaving them to their own
/// periodic checkpoints) opens the classic split-brain dupe — one side's
/// post-trade state persisted, the other's rolled back, and the traded items
/// exist twice. Same single-tx doctrine as `apply_corpse_loot` and
/// `save_stores_atomic`, spanning two characters instead of two stores.
#[allow(clippy::too_many_arguments)]
pub async fn commit_trade(
    pool: &SqlitePool,
    a_char_id: i64,
    a_inventory: &[InventoryRow],
    a_coins: Coins,
    a_events: &[ItemEventRow],
    b_char_id: i64,
    b_inventory: &[InventoryRow],
    b_coins: Coins,
    b_events: &[ItemEventRow],
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    for (char_id, rows, coins, events) in [
        (a_char_id, a_inventory, a_coins, a_events),
        (b_char_id, b_inventory, b_coins, b_events),
    ] {
        sqlx::query("DELETE FROM character_items WHERE char_id = ?1")
            .bind(char_id)
            .execute(&mut *tx)
            .await?;
        for row in rows {
            sqlx::query(
                "INSERT INTO character_items (char_id, location, slot, item_path, count)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(char_id)
            .bind(&row.location)
            .bind(row.slot)
            .bind(&row.item_path)
            .bind(row.count)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE characters SET platinum = ?1, gold = ?2, silver = ?3, copper = ?4
             WHERE id = ?5",
        )
        .bind(coins.platinum)
        .bind(coins.gold)
        .bind(coins.silver)
        .bind(coins.copper)
        .bind(char_id)
        .execute(&mut *tx)
        .await?;
        // Each side's queued ledger rows (the trade rows among them),
        // committed with the inventories and wallets they describe.
        write_item_events(&mut tx, events).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Operator password reset (the `reset_password` bin). Writes a fresh Argon2
/// hash AND deletes every session row for the account in ONE transaction, so
/// there is no window where the password has changed but an old session is
/// still usable. Returns `(account_id, sessions_purged)`.
///
/// Deliberately NOT reachable from the wire: an in-game or launcher-facing
/// "change my password" needs the OLD password re-verified and its own
/// rate-limit budget (`LoginRateLimiter` is keyed to Login and Register only,
/// so an unmetered endpoint here would be an Argon2 oracle). Operator tool
/// first; that flow is its own task.
pub async fn reset_password(
    pool: &SqlitePool,
    username: &str,
    new_password: &str,
) -> AuthResult<(i64, u64)> {
    validate_password(new_password)?;

    let row = sqlx::query("SELECT id FROM accounts WHERE username = ?1 COLLATE NOCASE")
        .bind(username)
        .fetch_optional(pool)
        .await?;
    let Some(row) = row else {
        return Err(AuthError::InvalidInput(format!(
            "no account named '{username}'"
        )));
    };
    let account_id: i64 = row.get("id");

    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(new_password.as_bytes(), &salt)?
        .to_string();

    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE accounts SET password_hash = ?1 WHERE id = ?2")
        .bind(&hash)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    let purged = sqlx::query("DELETE FROM sessions WHERE account_id = ?1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;

    Ok((account_id, purged))
}

#[cfg(test)]
mod test_support {
    //! Shared by the db test modules below.
    use super::*;
    use tempfile::TempDir;

    /// A migrated database in a fresh temp directory. Keep the `TempDir`
    /// bound for the life of the test: dropping it deletes the file.
    pub(super) async fn fresh_pool() -> (sqlx::SqlitePool, TempDir) {
        let tmp = TempDir::new().expect("tempdir");
        let url = format!("sqlite://{}?mode=rwc", tmp.path().join("test.db").display());
        let pool = open(&url).await.expect("open");
        migrate(&pool).await.expect("migrate");
        (pool, tmp)
    }

    /// Bound from birth (spell batch step 1): a new character loads with a
    /// bind at the starter spawn, never with none.
    #[tokio::test]
    async fn a_new_character_is_bound_at_the_starter_spawn() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "newborn", "password123", None)
            .await
            .expect("account");
        let char_id = create_character(&pool, account, "Newborn", "Human", "Warrior")
            .await
            .expect("char");
        let spawn = load_character(&pool, char_id).await.expect("load");
        let s = crate::world::STARTER_SPAWN;
        assert_eq!(
            spawn.bind.map(|b| b.pos),
            Some((s.x, s.y, s.z)),
            "a fresh character is bound where it spawns"
        );
    }
}

#[cfg(test)]
mod session_tests {
    //! A session is stored as its hash (a copy of the database redeems
    //! nothing), expired rows are purged, and an account holds at most
    //! `MAX_CHARACTERS_PER_ACCOUNT` characters.
    use super::test_support::fresh_pool;
    use super::*;

    #[tokio::test]
    async fn a_session_is_stored_as_its_hash_and_redeemed_only_by_the_token() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "hashed", "password123", None)
            .await
            .expect("account");
        let token_hex = issue_session(&pool, account).await.expect("session");
        let token = hex::decode(&token_hex).expect("hex");

        let stored: Vec<u8> = sqlx::query_scalar("SELECT token FROM sessions")
            .fetch_one(&pool)
            .await
            .expect("one row");
        assert_ne!(stored, token, "the token itself is never at rest");
        assert_eq!(
            stored,
            Sha256::digest(&token).to_vec(),
            "the row is keyed by the token's SHA-256"
        );

        // The client, holding the token, redeems it.
        assert_eq!(
            touch_session(&pool, &token_hex).await.expect("redeem"),
            account
        );
        // Someone holding the database (the stored bytes) does not.
        assert!(
            matches!(
                touch_session(&pool, &hex::encode(&stored)).await,
                Err(AuthError::SessionExpired)
            ),
            "the stored hash is not a session"
        );
    }

    #[tokio::test]
    async fn expired_sessions_are_purged_and_live_ones_kept() {
        let (pool, _tmp) = fresh_pool().await;
        let stale = create_account(&pool, "stale", "password123", None)
            .await
            .expect("stale account");
        let fresh = create_account(&pool, "fresh", "password123", None)
            .await
            .expect("fresh account");
        let stale_token = issue_session(&pool, stale).await.expect("stale session");
        let fresh_token = issue_session(&pool, fresh).await.expect("fresh session");
        sqlx::query("UPDATE sessions SET expires_at = ?1 WHERE account_id = ?2")
            .bind(Utc::now() - Duration::minutes(1))
            .bind(stale)
            .execute(&pool)
            .await
            .expect("age one session");

        assert_eq!(purge_expired_sessions(&pool).await.expect("purge"), 1);
        assert!(matches!(
            touch_session(&pool, &stale_token).await,
            Err(AuthError::SessionExpired)
        ));
        assert_eq!(
            touch_session(&pool, &fresh_token)
                .await
                .expect("still live"),
            fresh
        );
        assert_eq!(purge_expired_sessions(&pool).await.expect("again"), 0);
    }

    #[tokio::test]
    async fn an_account_holds_at_most_the_cap_until_one_is_deleted() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "crowded", "password123", None)
            .await
            .expect("account");
        let mut ids = Vec::new();
        for i in 0..MAX_CHARACTERS_PER_ACCOUNT {
            let name = format!("Alt{}", char::from(b'a' + u8::try_from(i).expect("small")));
            ids.push(
                create_character(&pool, account, &name, "Human", "Warrior")
                    .await
                    .unwrap_or_else(|e| panic!("character {name}: {e}")),
            );
        }
        let refused = create_character(&pool, account, "Altz", "Human", "Warrior").await;
        assert!(
            matches!(refused, Err(AuthError::CharacterCapReached(_))),
            "the one past the cap is refused: {refused:?}"
        );
        // Refused means nothing was written: no row, and no kit for a row.
        let live = list_characters(&pool, account).await.expect("list");
        assert_eq!(
            i64::try_from(live.len()).expect("len"),
            MAX_CHARACTERS_PER_ACCOUNT
        );
        let kit_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM character_items ci JOIN characters c ON c.id = ci.char_id
             WHERE c.account_id = ?1",
        )
        .bind(account)
        .fetch_one(&pool)
        .await
        .expect("kit rows");
        let kit_len = i64::try_from(
            crate::world::starter_kit::starter_kit("Warrior")
                .expect("a Warrior has a kit")
                .len(),
        )
        .expect("len");
        assert_eq!(
            kit_rows,
            MAX_CHARACTERS_PER_ACCOUNT * kit_len,
            "no kit row from the refused character"
        );

        delete_character(&pool, account, ids[0])
            .await
            .expect("delete one");
        create_character(&pool, account, "Altz", "Human", "Warrior")
            .await
            .expect("room again");
    }
}

#[cfg(test)]
mod invite_tests {
    //! One code makes one account, in the same transaction; a refused name
    //! leaves the code unspent; revoked and malformed codes are refused.
    use super::test_support::fresh_pool;
    use super::*;

    #[tokio::test]
    async fn an_invite_makes_one_account_and_is_spent_by_it() {
        let (pool, _tmp) = fresh_pool().await;
        let codes = create_invites(&pool, 2, Some("for Sam"))
            .await
            .expect("mint");
        assert_eq!(codes.len(), 2);
        assert!(codes[0].len() == INVITE_CODE_BYTES * 2 && codes[0] != codes[1]);

        // Typed with dashes and capitals: still the same code.
        let (head, tail) = codes[0].split_at(16);
        let typed = format!("{}-{}", head.to_uppercase(), tail);
        let id = create_account_with_invite(&pool, "sam", "longpassword", None, &typed)
            .await
            .expect("register with a fresh code");
        assert!(id > 0);

        // The same code again: spent.
        assert!(
            matches!(
                create_account_with_invite(&pool, "sam2", "longpassword", None, &codes[0]).await,
                Err(AuthError::InviteInvalid(m)) if m == INVITE_REFUSAL
            ),
            "a spent code registers nobody else"
        );
        // Its row says who spent it.
        let rows = list_invites(&pool).await.expect("list");
        let spent = rows.iter().find(|r| r.code == codes[0]).expect("row");
        assert_eq!(spent.redeemed_by.as_deref(), Some("sam"));
        assert!(spent.redeemed_at.is_some() && spent.revoked_at.is_none());
        assert_eq!(spent.note.as_deref(), Some("for Sam"));
        // Revoking a spent code does nothing.
        assert_eq!(
            revoke_invite(&pool, &codes[0]).await.expect("revoke"),
            RevokeOutcome::AlreadyRedeemed
        );
    }

    /// Two registrations racing on one code: exactly one account. The burn is
    /// the first statement of each transaction, so SQLite's single writer
    /// serialises them and the loser's guarded UPDATE changes no row.
    #[tokio::test]
    async fn two_registrations_racing_on_one_code_make_one_account() {
        let (pool, _tmp) = fresh_pool().await;
        let code = create_invites(&pool, 1, None)
            .await
            .expect("mint")
            .remove(0);
        let (a, b) = tokio::join!(
            create_account_with_invite(&pool, "racer_a", "longpassword", None, &code),
            create_account_with_invite(&pool, "racer_b", "longpassword", None, &code),
        );
        let won = [a.is_ok(), b.is_ok()].iter().filter(|w| **w).count();
        assert_eq!(won, 1, "one winner: {a:?} / {b:?}");
        for r in [&a, &b] {
            if let Err(e) = r {
                assert!(
                    matches!(e, AuthError::InviteInvalid(_)),
                    "the loser is refused as spent: {e}"
                );
            }
        }
        let accounts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(accounts, 1);
    }

    #[tokio::test]
    async fn a_refused_name_leaves_the_code_unspent() {
        let (pool, _tmp) = fresh_pool().await;
        create_account(&pool, "taken", "longpassword", None)
            .await
            .expect("existing");
        let code = create_invites(&pool, 1, None)
            .await
            .expect("mint")
            .remove(0);
        assert!(
            matches!(
                create_account_with_invite(&pool, "TAKEN", "longpassword", None, &code).await,
                Err(AuthError::NameTaken)
            ),
            "the name refusal comes through"
        );
        // A bad password is refused before the code is touched at all.
        assert!(matches!(
            create_account_with_invite(&pool, "fresh", "short", None, &code).await,
            Err(AuthError::InvalidInput(_))
        ));
        // And the code still works for the retry.
        create_account_with_invite(&pool, "fresh", "longpassword", None, &code)
            .await
            .expect("the code survived the refused attempts");
    }

    #[tokio::test]
    async fn revoked_unknown_and_malformed_codes_are_refused() {
        let (pool, _tmp) = fresh_pool().await;
        let code = create_invites(&pool, 1, None)
            .await
            .expect("mint")
            .remove(0);
        assert_eq!(
            revoke_invite(&pool, &code).await.expect("revoke"),
            RevokeOutcome::Revoked
        );
        assert_eq!(
            revoke_invite(&pool, &code).await.expect("revoke again"),
            RevokeOutcome::AlreadyRevoked
        );
        for bad in [
            code.as_str(),
            "00000000000000000000000000000000",
            "not-a-code",
            "",
        ] {
            assert!(
                matches!(
                    create_account_with_invite(&pool, "nobody", "longpassword", None, bad).await,
                    Err(AuthError::InviteInvalid(m)) if m == INVITE_REFUSAL
                ),
                "refused with the one line: {bad:?}"
            );
        }
        assert_eq!(
            revoke_invite(&pool, "not-a-code").await.expect("revoke"),
            RevokeOutcome::NoSuchCode
        );
        // Nothing was created along the way.
        assert!(verify_login(&pool, "nobody", "longpassword").await.is_err());
    }
}

#[cfg(test)]
mod ban_tests {
    //! The operator ban: login is refused with the reason, every session dies
    //! in the same transaction, and an unban restores the account cleanly.
    use super::test_support::fresh_pool;
    use super::*;

    #[tokio::test]
    async fn ban_refuses_login_and_kills_sessions_and_unban_restores() {
        let (pool, _tmp) = fresh_pool().await;
        create_account(&pool, "griefer", "longpassword", None)
            .await
            .expect("create");
        let session = issue_session(&pool, 1).await.expect("session");
        assert!(
            touch_session(&pool, &session).await.is_ok(),
            "live before the ban"
        );

        let out = set_account_banned(&pool, "GRIEFER", true, Some("  corpse camping  "))
            .await
            .expect("ban")
            .expect("account exists (lookup is case-insensitive)");
        assert_eq!(out.account_id, 1);
        assert!(!out.was_banned);
        assert_eq!(out.sessions_purged, 1);

        assert!(
            matches!(
                verify_login(&pool, "griefer", "wrongpassword").await,
                Err(AuthError::AuthFailed)
            ),
            "a banned account with the WRONG password answers like any wrong password \
             (the ban is never an account-existence oracle)"
        );
        assert!(
            matches!(
                verify_login(&pool, "griefer", "longpassword").await,
                Err(AuthError::Banned(reason)) if reason == "corpse camping"
            ),
            "a banned account is refused with the trimmed reason, even with the right password"
        );
        assert!(
            touch_session(&pool, &session).await.is_err(),
            "a session minted before the ban must not outlive it"
        );
        assert_eq!(
            out.reason.as_deref(),
            Some("corpse camping"),
            "the outcome reports what is stored"
        );
        assert!(account_is_banned(&pool, 1).await.expect("read flag"));
        assert_eq!(
            banned_account_ids(&pool).await.expect("sweep query"),
            vec![1],
            "the world loop's sweep sees the ban"
        );

        // The in-flight login: its `is_banned` read happened before the ban,
        // its Argon2 verify ran across it, and its session row lands AFTER
        // the ban's purge committed. Redemption must still refuse it.
        let late = issue_session(&pool, 1).await.expect("late session");
        assert!(
            matches!(touch_session(&pool, &late).await, Err(AuthError::Banned(_))),
            "a session that slipped in after the purge is still unusable"
        );

        // Re-banning without a reason purges again and keeps the reason.
        let again = set_account_banned(&pool, "griefer", true, None)
            .await
            .expect("re-ban")
            .expect("account exists");
        assert!(again.was_banned);
        assert_eq!(again.sessions_purged, 1, "the late session is purged");
        assert_eq!(again.reason.as_deref(), Some("corpse camping"));

        let out = set_account_banned(&pool, "griefer", false, None)
            .await
            .expect("unban")
            .expect("account exists");
        assert!(out.was_banned);
        assert_eq!(out.sessions_purged, 0, "an unban purges nothing");
        assert!(
            verify_login(&pool, "griefer", "longpassword").await.is_ok(),
            "an unbanned account logs in again"
        );
        let reason: Option<String> =
            sqlx::query_scalar("SELECT ban_reason FROM accounts WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("read reason");
        assert_eq!(reason, None, "an unban clears the reason");
        assert!(!account_is_banned(&pool, 1).await.expect("read flag"));
        assert!(
            banned_account_ids(&pool)
                .await
                .expect("sweep query")
                .is_empty(),
            "an unban takes the account out of the sweep"
        );
        assert!(
            account_is_banned(&pool, 999).await.expect("read flag"),
            "an unknown account fails closed"
        );
    }

    #[tokio::test]
    async fn ban_of_an_unknown_account_is_none_and_the_reason_is_bounded() {
        let (pool, _tmp) = fresh_pool().await;
        assert_eq!(
            set_account_banned(&pool, "nobody", true, Some("x"))
                .await
                .expect("query"),
            None
        );

        create_account(&pool, "someone", "longpassword", None)
            .await
            .expect("create");
        // A blank reason on a first ban stores nothing, not an empty string.
        let out = set_account_banned(&pool, "someone", true, Some("   "))
            .await
            .expect("ban")
            .expect("account exists");
        assert_eq!(out.reason, None);
        let reason: Option<String> =
            sqlx::query_scalar("SELECT ban_reason FROM accounts WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("read reason");
        assert_eq!(reason, None);

        // A long reason is cut, and the outcome reports the cut text.
        let out = set_account_banned(&pool, "someone", true, Some(&"y".repeat(5_000)))
            .await
            .expect("ban")
            .expect("account exists");
        assert_eq!(out.reason.as_ref().map(|r| r.len()), Some(BAN_REASON_MAX));
        let reason: Option<String> =
            sqlx::query_scalar("SELECT ban_reason FROM accounts WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("read reason");
        assert_eq!(reason, out.reason);
    }
}

#[cfg(test)]
mod gm_audit_tests {
    //! The audit writer: rows land with the actor, the character and the
    //! command as issued; an empty batch writes nothing; and a batch is one
    //! transaction, so a bad row takes the rest down with it instead of
    //! leaving a half-written tick.
    use super::test_support::fresh_pool;
    use super::*;

    fn row(actor_account: i64, target_char: i64, command: &str, args: &str) -> GmActionRow {
        GmActionRow {
            actor_account,
            target_char,
            command: command.to_string(),
            args: args.to_string(),
        }
    }

    #[tokio::test]
    async fn audit_rows_land_in_order_with_actor_and_character() {
        let (pool, _tmp) = fresh_pool().await;
        create_account(&pool, "auditor", "longpassword", None)
            .await
            .expect("create account");
        let char_id = create_character(&pool, 1, "Auditor", "Human", "Warrior")
            .await
            .expect("create character");

        record_gm_actions(&pool, &[])
            .await
            .expect("an empty batch is a no-op");
        record_gm_actions(
            &pool,
            &[
                row(1, char_id, "heal_self", "amount=50 via=gm"),
                row(1, char_id, "give", "item=\"Bread Loaf\" qty=1 via=gm"),
            ],
        )
        .await
        .expect("record");

        let rows = sqlx::query(
            "SELECT actor_account, target_account, target_char, command, args
             FROM gm_actions ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .expect("read back");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get::<i64, _>("actor_account"), 1);
        assert_eq!(rows[0].get::<i64, _>("target_account"), 1);
        assert_eq!(rows[0].get::<i64, _>("target_char"), char_id);
        assert_eq!(rows[0].get::<String, _>("command"), "heal_self");
        assert_eq!(rows[1].get::<String, _>("command"), "give");
        assert_eq!(
            rows[1].get::<String, _>("args"),
            "item=\"Bread Loaf\" qty=1 via=gm"
        );
    }

    #[tokio::test]
    async fn a_bad_row_rolls_the_whole_batch_back() {
        let (pool, _tmp) = fresh_pool().await;
        create_account(&pool, "auditor", "longpassword", None)
            .await
            .expect("create account");
        let char_id = create_character(&pool, 1, "Auditor", "Human", "Warrior")
            .await
            .expect("create character");

        // Account 999 does not exist: the foreign key refuses it.
        let result = record_gm_actions(
            &pool,
            &[
                row(1, char_id, "heal_self", "amount=1"),
                row(999, char_id, "give", "x"),
            ],
        )
        .await;
        assert!(result.is_err(), "an unknown actor account must be refused");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM gm_actions")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(count, 0, "the good row must not survive the failed batch");
    }
}

#[cfg(test)]
mod reset_password_tests {
    //! The operator reset: the new password works, the OLD one stops working,
    //! and every session dies with it (a live session outliving a reset is the
    //! whole reason the purge is in the same transaction).
    use super::test_support::fresh_pool;
    use super::*;

    #[tokio::test]
    async fn reset_swaps_the_password_and_kills_every_session() {
        let (pool, _tmp) = fresh_pool().await;
        create_account(&pool, "forgetful", "oldpassword", None)
            .await
            .expect("create");
        // Two live sessions, as if they logged in from two machines.
        let s1 = issue_session(&pool, 1).await.expect("session 1");
        let _s2 = issue_session(&pool, 1).await.expect("session 2");
        assert!(
            verify_login(&pool, "forgetful", "oldpassword")
                .await
                .is_ok(),
            "the old password works before the reset"
        );

        let (id, purged) = reset_password(&pool, "forgetful", "brandnewpassword")
            .await
            .expect("reset");
        assert_eq!(id, 1);
        // Three, not two: `verify_login` mints a session of its own on success,
        // so the "old password works" probe above left one behind. That is the
        // point of the purge — every way in is closed, not just the ones the
        // operator knows about.
        assert_eq!(purged, 3, "every session for the account is purged");

        assert!(
            verify_login(&pool, "forgetful", "brandnewpassword")
                .await
                .is_ok(),
            "the new password works"
        );
        assert!(
            verify_login(&pool, "forgetful", "oldpassword")
                .await
                .is_err(),
            "the old password must stop working"
        );
        // The purged session token can no longer be redeemed.
        assert!(
            touch_session(&pool, &s1).await.is_err(),
            "a session minted before the reset must not outlive it"
        );
    }

    #[tokio::test]
    async fn reset_refuses_a_short_password_and_an_unknown_account() {
        let (pool, _tmp) = fresh_pool().await;
        create_account(&pool, "someone", "oldpassword", None)
            .await
            .expect("create");
        assert!(
            reset_password(&pool, "someone", "short").await.is_err(),
            "the floor that Register enforces applies here too"
        );
        assert!(
            verify_login(&pool, "someone", "oldpassword").await.is_ok(),
            "a refused reset leaves the old password intact"
        );
        assert!(reset_password(&pool, "nobody", "brandnewpassword")
            .await
            .is_err());
    }
}

#[cfg(test)]
mod corpse_loot_tests {
    //! Corpse / resurrection Slice 2 — the atomic corpse-loot persist. Locks the
    //! two outcomes of `apply_corpse_loot`: a PARTIAL loot rewrites the corpse row
    //! (it stays) while updating the looter, and a FULL loot DELETES the corpse in
    //! the SAME tx as the inventory write — so a crash can never drop the body
    //! while losing the gear. Each asserts the looter side AND the corpse side.
    use super::test_support::fresh_pool;
    use super::*;

    async fn wallet_cols(pool: &sqlx::SqlitePool, char_id: i64) -> (i64, i64, i64, i64) {
        sqlx::query_as("SELECT platinum, gold, silver, copper FROM characters WHERE id = ?1")
            .bind(char_id)
            .fetch_one(pool)
            .await
            .expect("wallet row")
    }

    /// Account + character + a corpse owned by them holding a sword, a shield, and
    /// 50 copper. Returns (char_id, corpse_id).
    async fn setup(pool: &sqlx::SqlitePool) -> (i64, i64) {
        let account = create_account(pool, "looter", "hunter2!", None)
            .await
            .expect("account");
        let char_id = create_character(pool, account, "Looter", "Human", "Warrior")
            .await
            .expect("char");
        let corpse_id = 2_000_000_000_i64;
        save_corpse(
            pool,
            corpse_id,
            char_id,
            "Looter",
            "test_zone",
            (1.0, 0.0, 2.0),
            protocol::world::Coins::from_copper(50),
            &[
                ("res://items/sword.tres".to_string(), 1, Some(0)),
                ("res://items/shield.tres".to_string(), 1, None),
            ],
            0,     // lost_xp
            false, // strip_owner: tests exercise corpse creation only
            None,  // owner_progress
            &[],   // ledger rows
        )
        .await
        .expect("save corpse");
        (char_id, corpse_id)
    }

    #[tokio::test]
    async fn partial_loot_rewrites_corpse_and_updates_looter() {
        let (pool, _tmp) = fresh_pool().await;
        let (char_id, corpse_id) = setup(&pool).await;

        // Owner took the sword + the coins; the shield stays on the corpse.
        let inv_rows = vec![InventoryRow {
            location: "base".into(),
            slot: 0,
            item_path: "res://items/sword.tres".into(),
            count: 1,
        }];
        apply_corpse_loot(
            &pool,
            char_id,
            &inv_rows,
            protocol::world::Coins::from_copper(50),
            corpse_id,
            &[("res://items/shield.tres".to_string(), 1, Some(1))],
            protocol::world::Coins::ZERO,
            false, // partial -> keep the corpse
            &[],
        )
        .await
        .expect("apply");

        // Looter got the sword + the coins.
        let inv = load_inventory(&pool, char_id).await.expect("inv");
        assert_eq!(inv.len(), 1);
        assert_eq!(inv[0].item_path, "res://items/sword.tres");
        assert_eq!(wallet_cols(&pool, char_id).await, (0, 0, 0, 50));

        // Corpse still exists, holding only the shield, its coins zeroed.
        let corpses = load_corpses(&pool).await.expect("corpses");
        assert_eq!(corpses.len(), 1);
        // The worn slot survives a partial loot, so a later loot can still
        // put the shield back on (corpse auto-re-equip).
        assert_eq!(
            corpses[0].items,
            vec![("res://items/shield.tres".to_string(), 1, Some(1))]
        );
        assert_eq!(corpses[0].coins, protocol::world::Coins::ZERO);
    }

    #[tokio::test]
    async fn full_loot_deletes_corpse_atomically() {
        let (pool, _tmp) = fresh_pool().await;
        let (char_id, corpse_id) = setup(&pool).await;

        // Owner took everything; the corpse is emptied -> delete it in this tx.
        let inv_rows = vec![
            InventoryRow {
                location: "base".into(),
                slot: 0,
                item_path: "res://items/sword.tres".into(),
                count: 1,
            },
            InventoryRow {
                location: "base".into(),
                slot: 1,
                item_path: "res://items/shield.tres".into(),
                count: 1,
            },
        ];
        apply_corpse_loot(
            &pool,
            char_id,
            &inv_rows,
            protocol::world::Coins::from_copper(50),
            corpse_id,
            &[],
            protocol::world::Coins::ZERO,
            true, // looted clean -> delete the corpse
            &[],
        )
        .await
        .expect("apply");

        // Corpse + its items are gone.
        let corpses = load_corpses(&pool).await.expect("corpses");
        assert!(
            corpses.is_empty(),
            "corpse should be deleted after a full loot"
        );
        let leftover: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM corpse_items WHERE corpse_id = ?1")
                .bind(corpse_id)
                .fetch_one(&pool)
                .await
                .expect("count");
        assert_eq!(leftover, 0, "corpse_items rows should be gone too");

        // Looter kept both items + the coins.
        let inv = load_inventory(&pool, char_id).await.expect("inv");
        assert_eq!(inv.len(), 2);
        assert_eq!(wallet_cols(&pool, char_id).await, (0, 0, 0, 50));
    }

    // Slice 3 — the corpse remembers the death's lost XP (for the res refund) and
    // its un-resurrected state across a save/load (a server restart).
    /// Death moves gear and coin from the player onto the corpse. Both halves
    /// must land together: a corpse written while the player kept their
    /// inventory means the items exist twice. Coin duplication is the worst
    /// case, being fungible and quiet.
    #[tokio::test]
    async fn save_corpse_strips_the_owner_in_the_same_transaction() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "striptest", "password123", None)
            .await
            .expect("account");
        let char_id = create_character(&pool, account, "Doomed", "Human", "Warrior")
            .await
            .expect("char");

        save_inventory(
            &pool,
            char_id,
            &[
                InventoryRow {
                    location: "base".into(),
                    slot: 0,
                    item_path: "res://items/sword.tres".into(),
                    count: 1,
                },
                InventoryRow {
                    location: "base".into(),
                    slot: 1,
                    item_path: "res://items/shield.tres".into(),
                    count: 1,
                },
            ],
        )
        .await
        .expect("seed inventory");
        save_coins(&pool, char_id, protocol::world::Coins::from_copper(1234))
            .await
            .expect("seed coins");

        save_corpse(
            &pool,
            2_000_000_500,
            char_id,
            "Doomed",
            "test_zone",
            (0.0, 0.0, 0.0),
            protocol::world::Coins::from_copper(1234),
            &[
                ("res://items/sword.tres".to_string(), 1, None),
                ("res://items/shield.tres".to_string(), 1, None),
            ],
            0,
            true, // strip_owner
            None,
            &[],
        )
        .await
        .expect("save corpse + strip");

        // The corpse holds everything...
        let corpses = load_corpses(&pool).await.expect("load corpses");
        let corpse = corpses
            .iter()
            .find(|c| c.char_id == char_id)
            .expect("corpse exists");
        assert_eq!(corpse.items.len(), 2, "corpse should hold both items");
        assert_eq!(
            corpse.coins.total_copper(),
            1234,
            "corpse should hold the coin"
        );

        // ...and the player holds none of it. Anything else is a duplication.
        let inv = load_inventory(&pool, char_id)
            .await
            .expect("load inventory");
        assert!(
            inv.is_empty(),
            "owner inventory must be empty after the strip, got {inv:?}"
        );
        assert_eq!(
            wallet_cols(&pool, char_id).await,
            (0, 0, 0, 0),
            "owner wallet must be zeroed after the strip"
        );
    }

    #[tokio::test]
    async fn corpse_lost_xp_round_trips() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "rez", "hunter2!", None)
            .await
            .expect("account");
        let char_id = create_character(&pool, account, "Rez", "Human", "Cleric")
            .await
            .expect("char");
        let corpse_id = 2_000_000_077_i64;
        save_corpse(
            &pool,
            corpse_id,
            char_id,
            "Rez",
            "test_zone",
            (3.0, 0.0, 4.0),
            protocol::world::Coins::ZERO,
            &[("res://items/staff.tres".to_string(), 1, Some(0))],
            500,   // lost_xp
            false, // strip_owner: tests exercise corpse creation only
            None,  // owner_progress
            &[],   // ledger rows
        )
        .await
        .expect("save");

        let loaded = load_corpses(&pool).await.expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].lost_xp, 500,
            "lost_xp must survive a save/load round-trip"
        );
        assert!(!loaded[0].resurrected, "a fresh corpse is not resurrected");
    }

    /// The resurrected flag and the refunded XP land in one transaction: the
    /// flag alone would spend the resurrection and lose the refund to a crash.
    #[tokio::test]
    async fn a_resurrection_saves_its_refund_with_the_flag() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "rezref", "hunter2!", None)
            .await
            .expect("account");
        let char_id = create_character(&pool, account, "Rezref", "Human", "Warrior")
            .await
            .expect("char");
        let corpse_id = 2_000_000_078_i64;
        save_corpse(
            &pool,
            corpse_id,
            char_id,
            "Rezref",
            "test_zone",
            (0.0, 0.0, 0.0),
            protocol::world::Coins::ZERO,
            &[],
            400,
            false,
            None,
            &[],
        )
        .await
        .expect("save");

        let refunded = XpProgress {
            xp: 123,
            xp_to_next: 9_000,
            level: 7,
        };
        set_corpse_resurrected(&pool, corpse_id, char_id, refunded)
            .await
            .expect("resurrect");

        let loaded = load_corpses(&pool).await.expect("load");
        assert!(loaded[0].resurrected, "the flag is set");
        let (xp, xp_to_next, level): (i64, i64, i64) =
            sqlx::query_as("SELECT xp, xp_to_next, level FROM characters WHERE id = ?1")
                .bind(char_id)
                .fetch_one(&pool)
                .await
                .expect("xp row");
        assert_eq!(
            (xp, xp_to_next, level),
            (123, 9_000, 7),
            "the refund is saved with the flag"
        );
    }

    // Server-authoritative quest rewards — a completion persists across a
    // save/load (so a relogged character can't re-turn-in the same quest),
    // and recording twice is a harmless no-op.
    #[tokio::test]
    async fn quest_completion_round_trips_once_per_character() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "quests", "hunter2!", None)
            .await
            .expect("account");
        let char_id = create_character(&pool, account, "Quests", "Human", "Warrior")
            .await
            .expect("char");

        let spawn = load_character(&pool, char_id).await.expect("load");
        assert!(
            spawn.completed_quests.is_empty(),
            "fresh char has no completions"
        );

        record_quest_completion(
            &pool,
            char_id,
            "wolf_threat",
            XpProgress {
                xp: 0,
                xp_to_next: 1000,
                level: 1,
            },
        )
        .await
        .expect("record");
        record_quest_completion(
            &pool,
            char_id,
            "wolf_threat",
            XpProgress {
                xp: 0,
                xp_to_next: 1000,
                level: 1,
            },
        )
        .await
        .expect("repeat is a no-op");
        record_quest_completion(
            &pool,
            char_id,
            "rotfang_hunt",
            XpProgress {
                xp: 0,
                xp_to_next: 1000,
                level: 1,
            },
        )
        .await
        .expect("record 2nd");

        let spawn = load_character(&pool, char_id).await.expect("reload");
        let mut done = spawn.completed_quests.clone();
        done.sort();
        assert_eq!(
            done,
            vec!["rotfang_hunt".to_string(), "wolf_threat".to_string()]
        );
    }

    // Quest phase 2 (PD_W0024) — the active journal round-trips: an accept
    // (zeroed progress) persists, a counted kill's upsert overwrites it, a
    // delete (abandon / turn-in) removes it, and a malformed progress blob
    // degrades to empty (which objectives_met treats as NOT met) instead of
    // failing the whole character load.
    #[tokio::test]
    async fn active_quest_progress_round_trips() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "journal", "hunter2!", None)
            .await
            .expect("account");
        let char_id = create_character(&pool, account, "Journal", "Human", "Warrior")
            .await
            .expect("char");

        let spawn = load_character(&pool, char_id).await.expect("load");
        assert!(
            spawn.active_quests.is_empty(),
            "fresh char has an empty journal"
        );

        // Accept seeds zeros; a counted kill upserts the new counts.
        save_quest_progress(&pool, char_id, "wolf_threat", &[0])
            .await
            .expect("accept");
        save_quest_progress(&pool, char_id, "wolf_threat", &[3])
            .await
            .expect("upsert");
        save_quest_progress(&pool, char_id, "rat_infestation", &[0])
            .await
            .expect("accept 2nd");

        let spawn = load_character(&pool, char_id).await.expect("reload");
        let mut active = spawn.active_quests.clone();
        active.sort();
        assert_eq!(
            active,
            vec![
                ("rat_infestation".to_string(), vec![0]),
                ("wolf_threat".to_string(), vec![3]),
            ],
        );

        // Abandon / turn-in drops the row; deleting twice is a no-op.
        delete_active_quest(&pool, char_id, "wolf_threat")
            .await
            .expect("delete");
        delete_active_quest(&pool, char_id, "wolf_threat")
            .await
            .expect("repeat no-op");
        let spawn = load_character(&pool, char_id).await.expect("reload 2");
        assert_eq!(
            spawn.active_quests,
            vec![("rat_infestation".to_string(), vec![0])]
        );

        // A hand-corrupted progress blob must not fail the load — it comes
        // back as empty progress (not met), never as a free turn-in.
        sqlx::query("UPDATE active_quests SET progress = 'not json' WHERE char_id = ?1")
            .bind(char_id)
            .execute(&pool)
            .await
            .expect("corrupt");
        let spawn = load_character(&pool, char_id)
            .await
            .expect("load survives corruption");
        assert_eq!(
            spawn.active_quests,
            vec![("rat_infestation".to_string(), Vec::new())]
        );
    }

    // XP curve — a character saved on a previous curve (the old 1.5x geometric
    // band often saturated to i32::MAX) must be reconciled onto the live cubic
    // curve + level cap on load, so the death-penalty math and the bar never see
    // the stale multi-billion band and a stored level can't sit above the cap.
    #[tokio::test]
    async fn load_reconciles_stale_xp_curve() {
        let (pool, _tmp) = fresh_pool().await;
        let account = create_account(&pool, "old", "hunter2!", None)
            .await
            .expect("account");
        let char_id = create_character(&pool, account, "Fert", "Human", "Warrior")
            .await
            .expect("char");

        // A high-level old save: a level above the cap, the i32::MAX-saturated
        // band, and xp far past the new (much smaller) band.
        sqlx::query("UPDATE characters SET level = ?1, xp = ?2, xp_to_next = ?3 WHERE id = ?4")
            .bind(75_i64)
            .bind(1_771_674_013_i64)
            .bind(2_147_483_647_i64) // old i32::MAX band
            .bind(char_id)
            .execute(&pool)
            .await
            .expect("update");

        let spawn = load_character(&pool, char_id).await.expect("load");
        let cap = crate::world::skills::MAX_LEVEL;
        assert_eq!(
            spawn.level, cap,
            "a stored level above the cap clamps to it"
        );
        assert_eq!(
            spawn.xp_to_next,
            crate::char_data::xp_to_next_for(cap),
            "the band must be the live cubic band, not the stale i32::MAX value",
        );
        assert_eq!(
            spawn.xp, spawn.xp_to_next,
            "over-band stored xp clamps to a full bar"
        );
        assert!(
            spawn.xp_to_next < 100_000_000,
            "the new band is tens of millions, not billions"
        );
    }
}
