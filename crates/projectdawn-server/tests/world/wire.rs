//! What reaches the server underneath the messages: datagrams and packets no
//! honest client makes, sent from a logged-in client's own session. The
//! server's side of it is `world/transport.rs`.

use crate::common::*;
use renetcode::NetcodeClient;

/// A client with the network library taken off: it holds its own netcode
/// session (so its packets are signed and sealed as any player's are) and
/// sends whatever bytes it is told to.
struct RawClient {
    netcode: NetcodeClient,
    socket: UdpSocket,
    server: SocketAddr,
    /// The sequence number the next renet packet carries.
    sequence: u64,
}

impl RawClient {
    /// The handshake alone: connected, and nothing said yet.
    async fn connect(token_bytes: Vec<u8>) -> Self {
        let connect_token = ConnectToken::read(&mut Cursor::new(&token_bytes[..])).expect("token");
        let server = connect_token.server_addresses[0].expect("a server address");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let netcode =
            NetcodeClient::new(now, ClientAuthentication::Secure { connect_token }).expect("new");
        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind");
        socket.set_nonblocking(true).expect("nonblocking");
        let mut this = Self {
            netcode,
            socket,
            server,
            sequence: 0,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !this.netcode.is_connected() {
            assert!(Instant::now() < deadline, "no netcode handshake in 5 s");
            this.pump().await;
        }
        this
    }

    /// One twentieth of a second of the session: what has come is read (and
    /// thrown away), and the session is kept alive.
    async fn pump(&mut self) {
        let mut buffer = [0u8; 1400];
        while let Ok((len, _)) = self.socket.recv_from(&mut buffer) {
            self.netcode.process_packet(&mut buffer[..len]);
        }
        if let Some((packet, to)) = self.netcode.update(TICK_DT) {
            let _ = self.socket.send_to(packet, to);
        }
        next_tick().await;
    }

    /// A packet as the network library would read it, sealed as this client's.
    fn send_packet(&mut self, packet: &[u8]) {
        let (to, sealed) = self
            .netcode
            .generate_payload_packet(packet)
            .expect("a packet this short is sealed");
        self.socket.send_to(sealed, to).expect("send");
    }

    /// Bytes as they are, from this client's own address.
    fn send_datagram(&self, bytes: &[u8]) {
        self.socket.send_to(bytes, self.server).expect("send");
    }

    /// One slice of a long message, as renet writes it, whatever the numbers
    /// in it say.
    fn send_slice(&mut self, kind: u8, channel: u8, message: u8, index: u8, of: u8, body: &[u8]) {
        let mut packet = vec![kind];
        packet.extend(varint(self.sequence));
        self.sequence += 1;
        packet.push(channel);
        packet.extend(varint(message.into()));
        packet.extend(varint(index.into()));
        packet.extend(varint(of.into()));
        packet.extend(varint(body.len() as u64));
        packet.extend_from_slice(body);
        self.send_packet(&packet);
    }
}

/// A number as renet writes one (QUIC's varint), two bytes for anything past
/// 63.
fn varint(n: u64) -> Vec<u8> {
    if n < 64 {
        vec![n as u8]
    } else {
        assert!(n < 16_384);
        ((n as u16) | 0x4000).to_be_bytes().to_vec()
    }
}

/// renet's packet kinds a slice comes in.
const RELIABLE_SLICE: u8 = 2;
const UNRELIABLE_SLICE: u8 = 3;
/// What a slice holds, all but the last.
const SLICE: [u8; 1200] = [0; 1200];

/// Someone who plays on while another client does its worst: in the world and
/// answered.
async fn still_answered(h: &Harness, c: &mut WorldClient, after: &str) {
    let ended = h.world.as_ref().expect("the world").is_finished();
    assert!(!ended, "the world ended after {after}");
    c.send_say("still here");
    c.send_consider(Some("nobody_of_that_name"), None);
    let answer = c
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::ChatMessage { .. })
        })
        .await;
    assert!(answer.is_some(), "no answer from the world after {after}");
}

/// A slice that says it is the sixth of two reached past the end of a list
/// inside the network library: one packet from one modified client, and the
/// world was gone for everybody. Now its sender goes and nobody else notices.
#[tokio::test]
async fn a_slice_past_the_end_of_its_message_ends_nobody_elses_game() {
    let h = start_both().await;
    let (session, char_id, token) =
        provision_client(&h.auth_url, "honest", "Honest", "Human", "Warrior").await;
    let mut honest = WorldClient::start(token, &session, char_id).await;

    let (_, _, token) =
        provision_client(&h.auth_url, "raw_one", "Rawone", "Human", "Warrior").await;
    let mut raw = RawClient::connect(token).await;
    raw.send_slice(RELIABLE_SLICE, CHANNEL_SYSTEM, 0, 5, 2, &SLICE);
    honest.pump_alive_for(Duration::from_millis(500)).await;
    still_answered(&h, &mut honest, "a slice past the end of its message").await;
}

/// The same on the channel nothing waits for.
#[tokio::test]
async fn an_unreliable_slice_past_the_end_ends_nobody_elses_game() {
    let h = start_both().await;
    let (session, char_id, token) =
        provision_client(&h.auth_url, "honest", "Honest", "Human", "Warrior").await;
    let mut honest = WorldClient::start(token, &session, char_id).await;

    let (_, _, token) =
        provision_client(&h.auth_url, "raw_one", "Rawone", "Human", "Warrior").await;
    let mut raw = RawClient::connect(token).await;
    raw.send_slice(UNRELIABLE_SLICE, CHANNEL_POSITION, 0, 5, 2, &SLICE);
    honest.pump_alive_for(Duration::from_millis(500)).await;
    still_answered(&h, &mut honest, "an unreliable slice past the end").await;
}

/// Eighteen bytes from a player's own address, signed by nobody: a sequence
/// number said to be longer than one can be, and one too short to hold its
/// own seal. Either ended the world before it was even decrypted, so whoever
/// could write a player's address on a datagram needed no account at all.
#[tokio::test]
async fn a_datagram_too_short_for_its_own_seal_ends_nobodys_game() {
    let h = start_both().await;
    let (session, char_id, token) =
        provision_client(&h.auth_url, "honest", "Honest", "Human", "Warrior").await;
    let mut honest = WorldClient::start(token, &session, char_id).await;

    let (_, _, token) =
        provision_client(&h.auth_url, "raw_one", "Rawone", "Human", "Warrior").await;
    let raw = RawClient::connect(token).await;
    for prefix in [0xF5u8, 0x95, 0x85, 0x45, 0x84, 0xFF] {
        let mut datagram = [0u8; 18];
        datagram[0] = prefix;
        raw.send_datagram(&datagram);
    }
    honest.pump_alive_for(Duration::from_millis(500)).await;
    still_answered(&h, &mut honest, "a datagram too short for its seal").await;
}

/// A login that is refused is told why, and then it goes, whether or not it
/// cares to: a modified client that ignored the kick and kept its session
/// alive held one of the world's places until the server was restarted. An
/// account may have eight characters, and every one of them was a place.
#[tokio::test]
async fn a_refused_login_that_will_not_leave_is_put_out() {
    let h = start_both().await;
    let (_, _, token) =
        provision_client(&h.auth_url, "stayer", "Stayer", "Human", "Warrior").await;
    let pool = db::open(&h.db_url).await.expect("open pool");
    db::set_account_banned(&pool, "stayer", true, Some("test ban"))
        .await
        .expect("ban")
        .expect("account exists");

    // It says nothing, reads nothing and answers every keep-alive.
    let mut raw = RawClient::connect(token).await;
    let connected = Instant::now();
    while raw.netcode.is_connected() && connected.elapsed() < Duration::from_secs(4) {
        raw.pump().await;
    }
    assert!(
        !raw.netcode.is_connected(),
        "a refused login still holds its place after {:?}",
        connected.elapsed()
    );
    assert!(
        connected.elapsed() > Duration::from_millis(700),
        "put out after {:?}, before the reason could reach it",
        connected.elapsed()
    );
}

/// The player of a body still lingering after a cut link may not come back
/// until it is gone, and what a refused login says is nobody's. It has the
/// body's own id, so until 2026-12-31 the body did what it said: everything
/// but walk, in the half minute its player was supposed to be out of the game.
#[tokio::test]
async fn a_refused_relogin_does_nothing_with_the_body_it_left() {
    let h = start_both().await;
    let (session, char_id, token) =
        provision_client(&h.auth_url, "cut_off", "Cutoff", "Human", "Warrior").await;
    let mut cut = WorldClient::start(token, &session, char_id).await;
    let (w_session, w_char, w_token) =
        provision_client(&h.auth_url, "witness", "Witness", "Human", "Warrior").await;
    let mut witness = WorldClient::start(w_token, &w_session, w_char).await;

    let said = |text: &'static str| {
        move |m: &ServerWorldMsg| matches!(m, ServerWorldMsg::ChatMessage { text: t, .. } if t == text)
    };
    // They stand together, and the witness hears it.
    cut.send_say("before");
    tick_one(&mut cut.client, &mut cut.transport);
    let before = witness
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), said("before"))
        .await;
    assert!(before.is_some(), "the two stand within hearing");

    // The link goes, with no word said: the body lingers.
    cut.transport.disconnect();
    witness.pump_alive_for(Duration::from_millis(500)).await;

    // The player comes back at once, is refused, and does not leave.
    let token = request_world_token(&h.auth_url, &session, char_id).await;
    let mut back = WorldClient::handshake_and_connect(token, &session, char_id).await;
    let kick = back
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(3), |m| {
            matches!(m, ServerWorldMsg::Kick { .. })
        })
        .await;
    assert!(kick.is_some(), "refused while the body lingers");
    back.send_say("after");
    for _ in 0..4 {
        tick_one(&mut back.client, &mut back.transport);
        next_tick().await;
    }
    let after = witness
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(1), said("after"))
        .await;
    assert!(after.is_none(), "a body did what a refused login said");
    let told = Instant::now();
    while !back.client.is_disconnected() && told.elapsed() < Duration::from_secs(3) {
        tick_one(&mut back.client, &mut back.transport);
        next_tick().await;
    }
    assert!(back.client.is_disconnected(), "and the refused login is put out");

    // The body is still there for its half minute: its player's coming and
    // going took nothing from the clock and gave nothing to it.
    let gone = witness
        .wait_for(CHANNEL_SYSTEM, Duration::from_secs(1), |m| {
            matches!(m, ServerWorldMsg::EntityDespawn { id } if *id == char_id as u64)
        })
        .await;
    assert!(gone.is_none(), "the body lingers yet");
}
