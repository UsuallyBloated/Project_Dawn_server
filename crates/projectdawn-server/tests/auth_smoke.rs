//! End-to-end smoke test for the auth WebSocket service.
//!
//! Spins up the auth server on an ephemeral port against a fresh
//! per-test SQLite file, then drives a tokio-tungstenite client through
//! the full Register → Login → CharCreate → CharList → CharDelete
//! → Logout flow. No external test client (wscat/websocat) required.

// Test code may unwrap and expect: a panic is the test failing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use futures_util::{SinkExt, StreamExt};
use projectdawn_server::{auth, db, Config};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::Message;

/// The auth service on its own minimum of 0.1.0: these tests are about the
/// flows, and say 0.1.0 at every login.
async fn start_server() -> (String, TempDir) {
    start_server_with_min(projectdawn_server::config::semver::Version {
        major: 0,
        minor: 1,
        patch: 0,
    })
    .await
}

async fn start_server_with_min(
    min_client_version: projectdawn_server::config::semver::Version,
) -> (String, TempDir) {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("auth_test.db");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let cfg = Config {
        auth_bind: "127.0.0.1:0".into(),
        world_bind: "127.0.0.1:0".into(),
        world_endpoint: "127.0.0.1:7777".into(),
        database_url: url.clone(),
        min_client_version,
        // Fixed bytes — auth tests never actually mint a token, so the
        // value doesn't matter; we just need *some* 32-byte array.
        netcode_private_key: projectdawn_server::config::NetcodeKey([0xA5; 32]),
        fizzles: true,
        panic_probe: None,
        terrain: None,
        obstacles: None,
        roamers: false,
        roam_table: None,
        tick_times: None,
        routes: None,
    };

    let pool = db::open(&url).await.expect("open pool");
    db::migrate(&pool).await.expect("migrate");

    let cfg = Arc::new(cfg);
    let (addr, _handle) = auth::serve_bound(cfg, pool).await.expect("bind");
    (format!("ws://{addr}"), tmp)
}

async fn rpc(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    payload: serde_json::Value,
) -> serde_json::Value {
    ws.send(Message::Text(payload.to_string()))
        .await
        .expect("send");
    let frame = ws.next().await.expect("frame").expect("ok frame");
    let text = match frame {
        Message::Text(t) => t.to_string(),
        other => panic!("unexpected non-text frame: {other:?}"),
    };
    serde_json::from_str(&text).expect("parse server json")
}

#[tokio::test]
async fn full_auth_flow() {
    let (url, _tmp) = start_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");

    // Register
    let resp = rpc(
        &mut ws,
        serde_json::json!({
            "type": "Register",
            "username": "tester",
            "password": "hunter2!",
            "email": null,
        }),
    )
    .await;
    assert_eq!(resp["type"], "RegisterOk", "register: {resp}");

    // Login
    let resp = rpc(
        &mut ws,
        serde_json::json!({
            "type": "Login",
            "username": "tester",
            "password": "hunter2!",
            "client_version": "0.1.0",
        }),
    )
    .await;
    assert_eq!(resp["type"], "LoginOk", "login: {resp}");
    let token = resp["session_token"].as_str().unwrap().to_string();

    // CharCreate
    let resp = rpc(
        &mut ws,
        serde_json::json!({
            "type": "CharCreate",
            "session_token": token,
            "name": "Chortle",
            "race": "Troll",
            "class": "Shadow Knight",
        }),
    )
    .await;
    assert_eq!(resp["type"], "CharCreated", "charcreate: {resp}");
    let char_id = resp["char_id"].as_i64().unwrap();

    // CharList
    let resp = rpc(
        &mut ws,
        serde_json::json!({ "type": "CharList", "session_token": token }),
    )
    .await;
    assert_eq!(resp["type"], "CharList");
    let chars = resp["characters"].as_array().unwrap();
    assert_eq!(chars.len(), 1);
    assert_eq!(chars[0]["name"], "Chortle");

    // CharDelete
    let resp = rpc(
        &mut ws,
        serde_json::json!({
            "type": "CharDelete",
            "session_token": token,
            "char_id": char_id,
        }),
    )
    .await;
    assert_eq!(resp["type"], "CharDeleted", "chardelete: {resp}");

    // Logout
    let resp = rpc(
        &mut ws,
        serde_json::json!({ "type": "Logout", "session_token": token }),
    )
    .await;
    assert_eq!(resp["type"], "LogoutOk", "logout: {resp}");
}

#[tokio::test]
async fn rejects_old_client_version() {
    let (url, _tmp) = start_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");

    rpc(
        &mut ws,
        serde_json::json!({
            "type": "Register",
            "username": "alice",
            "password": "hunter2!",
        }),
    )
    .await;

    let resp = rpc(
        &mut ws,
        serde_json::json!({
            "type": "Login",
            "username": "alice",
            "password": "hunter2!",
            "client_version": "0.0.9",
        }),
    )
    .await;
    assert_eq!(resp["type"], "Error");
    assert_eq!(resp["code"], "version_mismatch");
}

/// A server that runs at the minimum it compiles in, as the host does when its
/// `.env` says nothing (or names something older): the previous build (0.7.0,
/// the last one without Coldrun) is turned away at login with a line that tells the player
/// what to do; a build at the compiled minimum logs in. Without this the old
/// build logs in and plays in a world it draws wrongly, or sits at one it can
/// never enter, with nothing on screen to say why.
#[tokio::test]
async fn the_compiled_minimum_turns_the_previous_build_away_at_login() {
    use projectdawn_server::config::{effective_min_client_version, MIN_CLIENT_VERSION};
    // What `Config::load` computes for a host whose `.env` still names 0.1.0.
    let min = effective_min_client_version(Some("0.1.0")).expect("the compiled minimum");
    let (url, _tmp) = start_server_with_min(min).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");

    rpc(
        &mut ws,
        serde_json::json!({
            "type": "Register",
            "username": "carol",
            "password": "hunter2!",
        }),
    )
    .await;

    let old = rpc(
        &mut ws,
        serde_json::json!({
            "type": "Login",
            "username": "carol",
            "password": "hunter2!",
            "client_version": "0.11.0",
        }),
    )
    .await;
    assert_eq!(old["type"], "Error", "the previous build logged in: {old}");
    assert_eq!(old["code"], "version_mismatch", "{old}");
    let line = old["msg"].as_str().expect("a message");
    assert!(
        line.contains("out of date")
            && line.contains("0.11.0")
            && line.contains(MIN_CLIENT_VERSION),
        "the refusal must say what is wrong and what is needed: {line}"
    );

    let new = rpc(
        &mut ws,
        serde_json::json!({
            "type": "Login",
            "username": "carol",
            "password": "hunter2!",
            "client_version": MIN_CLIENT_VERSION,
        }),
    )
    .await;
    assert_eq!(new["type"], "LoginOk", "a current build was refused: {new}");
}

#[tokio::test]
async fn rejects_duplicate_username() {
    let (url, _tmp) = start_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");

    rpc(
        &mut ws,
        serde_json::json!({
            "type": "Register",
            "username": "bob",
            "password": "hunter2!",
        }),
    )
    .await;

    let resp = rpc(
        &mut ws,
        serde_json::json!({
            "type": "Register",
            "username": "BOB",
            "password": "differentpw",
        }),
    )
    .await;
    assert_eq!(resp["type"], "Error");
    assert_eq!(resp["code"], "name_taken");
}

/// A modified launcher sending a race or class the creation screen never
/// offers (the Revenant has a stat block, for the transformation) is refused
/// at creation; the sixteen races and eighteen classes still work.
#[tokio::test]
async fn character_creation_accepts_only_the_creation_lists() {
    let (url, _tmp) = start_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");
    let resp = rpc(
        &mut ws,
        serde_json::json!({
            "type": "Register", "username": "picker", "password": "hunter2!",
        }),
    )
    .await;
    assert_eq!(resp["type"], "RegisterOk", "{resp}");
    let resp = rpc(&mut ws, serde_json::json!({
        "type": "Login", "username": "picker", "password": "hunter2!", "client_version": "0.1.0",
    })).await;
    let session = resp["session_token"].as_str().expect("session").to_string();
    let resp = rpc(&mut ws, serde_json::json!({
        "type": "CharCreate", "session_token": session, "name": "Revvy", "race": "Revenant", "class": "Warrior",
    })).await;
    assert_eq!(
        resp["code"], "invalid_input",
        "a transformation is not a birth race: {resp}"
    );
    let resp = rpc(&mut ws, serde_json::json!({
        "type": "CharCreate", "session_token": session, "name": "Wardy", "race": "Human", "class": "Warlock",
    })).await;
    assert_eq!(
        resp["code"], "invalid_input",
        "a planned class is not playable yet: {resp}"
    );
    let resp = rpc(&mut ws, serde_json::json!({
        "type": "CharCreate", "session_token": session, "name": "Halfy", "race": "Halfling", "class": "Rogue",
    })).await;
    assert_eq!(resp["type"], "CharCreated", "a real pair creates: {resp}");
}

/// A world token is a place at the world's door, and the door has so many for everybody
/// together (`auth/world_tokens.rs`): an account is given twenty in a minute, the next is
/// refused with a line the launcher shows, and another account has its own.
#[tokio::test]
async fn an_account_is_given_so_many_ways_into_the_world_a_minute() {
    let (url, _tmp) = start_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");
    let mut ask = Vec::new();
    for name in ["greedy", "modest"] {
        let account = serde_json::json!({
            "type": "Register", "username": name, "password": "hunter2!",
        });
        assert_eq!(rpc(&mut ws, account).await["type"], "RegisterOk");
        let login = serde_json::json!({
            "type": "Login", "username": name, "password": "hunter2!", "client_version": "0.1.0",
        });
        let session = rpc(&mut ws, login).await["session_token"].clone();
        let character = serde_json::json!({
            "type": "CharCreate", "session_token": session,
            "name": name, "race": "Human", "class": "Warrior",
        });
        let char_id = rpc(&mut ws, character).await["char_id"].clone();
        ask.push(serde_json::json!({
            "type": "RequestWorldToken", "session_token": session, "char_id": char_id,
        }));
    }
    let [greedy, modest] = &ask[..] else {
        unreachable!()
    };
    for i in 0..20 {
        let given = rpc(&mut ws, greedy.clone()).await;
        assert_eq!(given["type"], "WorldConnectToken", "token {i}: {given}");
    }
    let refused = rpc(&mut ws, greedy.clone()).await;
    assert_eq!(refused["type"], "Error", "{refused}");
    let line = refused["msg"].as_str().expect("a message");
    assert!(line.contains("wait a minute"), "{line}");
    let given = rpc(&mut ws, modest.clone()).await;
    assert_eq!(
        given["type"], "WorldConnectToken",
        "another account: {given}"
    );
}

/// Somebody who sends without end over one connection is answered twenty times,
/// and then twice a second. The rest waits, and holds nobody else up.
#[tokio::test]
async fn a_connection_is_answered_at_its_own_pace() {
    let (url, _tmp) = start_server().await;
    let (mut flood, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");
    let ask = serde_json::json!({ "type": "CharList", "session_token": "00" });
    for _ in 0..200 {
        flood
            .send(Message::Text(ask.to_string()))
            .await
            .expect("send");
    }
    let (started, for_so_long) = (Instant::now(), Duration::from_secs(2));
    let mut answers = 0;
    while started.elapsed() < for_so_long {
        let left = for_so_long.saturating_sub(started.elapsed());
        if let Ok(frame) = tokio::time::timeout(left, flood.next()).await {
            frame.expect("still open").expect("an answer");
            answers += 1;
        }
    }
    assert!((20..=26).contains(&answers), "{answers} answers");

    let (mut other, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");
    let asked = Instant::now();
    assert_eq!(rpc(&mut other, ask).await["type"], "Error");
    assert!(asked.elapsed() < Duration::from_millis(500), "held up");
}

/// What a stranger registers with is kept as it is given, so it has an end.
#[tokio::test]
async fn an_address_or_a_password_without_end_is_refused() {
    let (url, _tmp) = start_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("connect");
    for (password, email, answer) in [
        (8, 255, "Error"),
        (129, 20, "Error"),
        (128, 254, "RegisterOk"),
    ] {
        let resp = rpc(
            &mut ws,
            serde_json::json!({
                "type": "Register",
                "username": "endless",
                "password": "p".repeat(password),
                "email": "e".repeat(email),
            }),
        )
        .await;
        assert_eq!(resp["type"], answer, "{password}, {email}: {resp}");
    }
}
