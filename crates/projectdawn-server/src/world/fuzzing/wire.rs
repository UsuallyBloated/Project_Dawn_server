//! The wire soak: random datagrams and packets through the world's real socket
//! (`world/transport.rs`) and the libraries under it, sent over the loopback
//! from a stranger, from somebody half way through logging in and from a
//! logged-in client with the library taken off it.
//!
//! Two rules. Whatever is let through must not panic a library: the transport
//! contains such a panic and counts it, and one is a failure here, since it is
//! a rule missing from the transport (three were, until 2026-12-31, and each
//! ended the world for everybody). And an honest player who was there all
//! along is still heard at the end.

use crate::world::transport::WorldTransport;
use crate::world::{
    bind_world_socket, connection_config, CHANNEL_POSITION, CHANNEL_SYSTEM, TICK_DT,
};
use arbitrary::Unstructured;
use protocol::world::WORLD_PROTOCOL_ID;
use renet::{ClientId, RenetClient, RenetServer};
use renetcode::{
    ClientAuthentication, ConnectToken, NetcodeClient, ServerAuthentication, ServerConfig,
    NETCODE_KEY_BYTES,
};
use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

/// The most things sent in one run, so a long input stays quick.
const MAX_STEPS: usize = 48;

/// How many can be in this world at once.
const PLACES: usize = 8;

/// The key that signs the sessions here; the world's own comes from its
/// configuration.
const KEY: [u8; NETCODE_KEY_BYTES] = [7; NETCODE_KEY_BYTES];

/// When every run begins, seconds since 1970: nothing here waits for a clock.
const START: Duration = Duration::from_secs(1_800_000_000);

/// What a run did, for the soak to see that it went where the rules bite.
#[derive(Debug, Default, Clone, Copy)]
pub struct WireReport {
    /// Datagrams sent that no session sealed.
    pub datagrams: usize,
    /// Packets sealed by the logged-in client's session, whatever was in them.
    pub packets: usize,
    /// Messages the world heard from the logged-in client.
    pub heard: usize,
    /// How often that client was disconnected for what it sent.
    pub dropped: usize,
}

impl std::ops::AddAssign for WireReport {
    fn add_assign(&mut self, o: Self) {
        self.datagrams += o.datagrams;
        self.packets += o.packets;
        self.heard += o.heard;
        self.dropped += o.dropped;
    }
}

/// One end of a session: a socket of its own, the sealed session over it, and
/// the library's channels over that.
pub(in crate::world) struct Peer {
    id: ClientId,
    socket: UdpSocket,
    pub(in crate::world) netcode: NetcodeClient,
    renet: RenetClient,
}

impl Peer {
    fn new(id: ClientId, world: SocketAddr) -> Self {
        Self::of(id, id as i64, world)
    }

    /// The character `id` of the account `account`.
    pub(in crate::world) fn of(id: ClientId, account: i64, world: SocketAddr) -> Self {
        let user_data = crate::world::packed(account, false, id);
        let connect_token = ConnectToken::generate(
            START,
            WORLD_PROTOCOL_ID,
            30,
            id,
            15,
            vec![world],
            Some(&user_data),
            &KEY,
        )
        .expect("a token for one address");
        Self {
            id,
            socket: loopback(),
            netcode: NetcodeClient::new(START, ClientAuthentication::Secure { connect_token })
                .expect("a session from its token"),
            renet: RenetClient::new(connection_config()),
        }
    }

    /// Reads what has come, and sends what the session and its channels owe.
    pub(in crate::world) fn turn(&mut self) {
        let mut buffer = [0u8; 1400];
        while let Ok((len, _)) = self.socket.recv_from(&mut buffer) {
            if let Some(packet) = self.netcode.process_packet(&mut buffer[..len]) {
                self.renet.process_packet(packet);
            }
        }
        if let Some((packet, to)) = self.netcode.update(TICK_DT) {
            let _ = self.socket.send_to(packet, to);
        }
        if !self.netcode.is_connected() {
            return;
        }
        self.renet.set_connected();
        self.renet.update(TICK_DT);
        for packet in self.renet.get_packets_to_send() {
            self.send(&packet);
        }
    }

    /// Puts `message` where the game puts all but its Moves.
    #[cfg(test)]
    pub(in crate::world) fn says(&mut self, message: Vec<u8>) {
        self.renet.send_message(CHANNEL_SYSTEM, message);
    }

    /// The messages that have come for it since it was last asked.
    #[cfg(test)]
    pub(in crate::world) fn has_heard(&mut self) -> Vec<Vec<u8>> {
        std::iter::from_fn(|| self.renet.receive_message(CHANNEL_SYSTEM))
            .map(|message| message.to_vec())
            .collect()
    }

    /// The link loses all that is on the way to it now.
    #[cfg(test)]
    pub(in crate::world) fn loses_what_has_come(&self) {
        while self.socket.recv_from(&mut [0u8; 1400]).is_ok() {}
    }

    /// Seals `packet` as this session's and sends it. The bytes that went.
    fn send(&mut self, packet: &[u8]) -> Vec<u8> {
        match self.netcode.generate_payload_packet(packet) {
            Ok((to, sealed)) => {
                let _ = self.socket.send_to(sealed, to);
                sealed.to_vec()
            }
            Err(_) => Vec::new(),
        }
    }
}

pub(in crate::world) fn loopback() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("a loopback socket");
    socket.set_nonblocking(true).expect("nonblocking");
    socket
}

/// The world's side: its transport, the channels over it, and what it heard.
pub(in crate::world) struct World {
    pub(in crate::world) at: SocketAddr,
    pub(in crate::world) transport: WorldTransport,
    pub(in crate::world) server: RenetServer,
    heard: Vec<(ClientId, Vec<u8>)>,
}

impl World {
    pub(in crate::world) fn new() -> Self {
        Self::begun_at(START)
    }

    /// A world whose machine's clock stood at `start`, since 1970.
    pub(in crate::world) fn begun_at(start: Duration) -> Self {
        // With the receive buffer the world has: a test may send as much
        // before it is read as the system's own would lose some of.
        let socket = bind_world_socket("127.0.0.1:0").expect("a loopback socket");
        let at = socket.local_addr().expect("its address");
        let config = ServerConfig {
            current_time: start,
            max_clients: PLACES,
            protocol_id: WORLD_PROTOCOL_ID,
            public_addresses: vec![at],
            authentication: ServerAuthentication::Secure { private_key: KEY },
        };
        Self {
            at,
            transport: WorldTransport::new(config, socket).expect("the transport"),
            server: RenetServer::new(connection_config()),
            heard: Vec::new(),
        }
    }

    /// A tick's worth of the network, as the world loop does it.
    pub(in crate::world) fn turn(&mut self) {
        self.turn_after(TICK_DT);
    }

    /// The same, `elapsed` after the last.
    fn turn_after(&mut self, elapsed: Duration) {
        self.server.update(TICK_DT);
        self.transport
            .advance(elapsed, &mut self.server)
            .expect("the loopback");
        while self.server.get_event().is_some() {}
        for id in self.server.clients_id() {
            for channel in [CHANNEL_SYSTEM, CHANNEL_POSITION] {
                while let Some(message) = self.server.receive_message(id, channel) {
                    self.heard.push((id, message.to_vec()));
                }
            }
        }
        self.transport.send_packets(&mut self.server);
        assert_eq!(
            self.transport.panics(),
            0,
            "something was let through that panics a library"
        );
    }

    /// `peer` logs in: request, challenge, answer, accepted.
    fn log_in(&mut self, id: ClientId) -> Peer {
        let mut peer = Peer::new(id, self.at);
        for _ in 0..12 {
            peer.turn();
            self.turn();
            if peer.netcode.is_connected() && self.server.is_connected(id) {
                return peer;
            }
        }
        panic!("{id} was not let in");
    }
}

/// Plays one run: see the head of this file.
pub fn wire(data: &[u8]) -> WireReport {
    let mut input = Unstructured::new(data);
    let mut report = WireReport::default();
    let mut world = World::new();
    let mut witness = world.log_in(1);
    let mut logins = 2;
    let mut raw = world.log_in(logins);
    let mut count = Count::default();
    let mut pending = Peer::new(7_777, world.at);
    pending.turn();
    world.turn();
    let stranger = loopback();
    // Datagrams already sent, to send again or spoil.
    let mut sent: Vec<Vec<u8>> = Vec::new();

    for _ in 0..MAX_STEPS {
        if input.is_empty() {
            break;
        }
        // A session's own packet as often as everything else together: what
        // no session sealed gets no further than the first library.
        if input.ratio(1, 2).unwrap_or(false) {
            let packet = match input.int_in_range(0..=3) {
                Ok(0) => bytes(&mut input, 1300),
                Ok(1) => spoiled_packet(&mut input),
                _ => made_up_packet(&mut input, &mut count).unwrap_or_default(),
            };
            sent.push(raw.send(&packet));
            report.packets += 1;
        } else {
            let datagram = match input.int_in_range(0..=4) {
                Ok(0) => bytes(&mut input, 1500),
                Ok(1) => {
                    // A head, and nothing behind it but its length.
                    let head = input.arbitrary().unwrap_or(0u8);
                    let mut d = vec![0u8; input.int_in_range(1..=40).unwrap_or(18)];
                    d[0] = head;
                    d
                }
                Ok(2) => {
                    // The right length for a session's opening.
                    let mut d = bytes(&mut input, 64);
                    d.resize(1 + 13 + 8 + 8 + 24 + 1024, 0);
                    d[0] = 0;
                    d
                }
                Ok(3) => input.choose(&sent).cloned().unwrap_or_default(),
                _ => {
                    let d = input.choose(&sent).cloned().unwrap_or_default();
                    spoiled(&mut input, d)
                }
            };
            let from = match input.int_in_range(0..=2) {
                Ok(0) => &stranger,
                Ok(1) => &pending.socket,
                _ => &raw.socket,
            };
            let _ = from.send_to(&datagram, world.at);
            report.datagrams += 1;
            if !datagram.is_empty() {
                sent.push(datagram);
            }
        }
        if input.ratio(1, 3).unwrap_or(true) {
            world.turn();
            witness.turn();
        }
        if !world.server.is_connected(raw.id) {
            report.dropped += 1;
            logins += 1;
            world.turn();
            raw = world.log_in(logins);
            count = Count::default();
        }
    }

    // Whoever was here all along is heard still.
    witness.renet.send_message(CHANNEL_SYSTEM, vec![1u8, 2, 3]);
    for _ in 0..4 {
        witness.turn();
        world.turn();
    }
    let heard = world
        .heard
        .iter()
        .any(|(id, m)| *id == witness.id && m[..] == [1, 2, 3]);
    assert!(heard, "an honest player was no longer heard");
    report.heard = world
        .heard
        .iter()
        .filter(|(id, _)| *id != witness.id)
        .count();
    report
}

/// Up to `most` bytes, the first few of them anything: what a message says is
/// nothing to the libraries, and a long one would use the run's input up.
fn bytes(input: &mut Unstructured<'_>, most: usize) -> Vec<u8> {
    let mut out = vec![3u8; input.int_in_range(0..=most).unwrap_or(0)];
    let anything = input.len().min(out.len()).min(24);
    if let Ok(some) = input.bytes(anything) {
        out[..anything].copy_from_slice(some);
    }
    out
}

/// Where a session's own counting has got to: a message is read only once
/// every one before it has come.
#[derive(Default)]
struct Count {
    sequence: u64,
    message: u64,
}

/// The next number, most of the time.
fn next(input: &mut Unstructured<'_>, count: &mut u64) -> arbitrary::Result<u64> {
    if input.ratio(4, 5)? {
        *count += 1;
        Ok(*count - 1)
    } else {
        likely(input, *count + 4)
    }
}

/// `whole` with a few bytes changed, its end cut off or something behind it.
fn spoiled(input: &mut Unstructured<'_>, mut whole: Vec<u8>) -> Vec<u8> {
    for _ in 0..input.int_in_range(0..=3).unwrap_or(0) {
        if whole.is_empty() {
            break;
        }
        let at = input.choose_index(whole.len()).unwrap_or(0);
        whole[at] = input.arbitrary().unwrap_or(0xFF);
    }
    match input.int_in_range(0..=3) {
        Ok(0) => {
            let keep = input.int_in_range(0..=whole.len()).unwrap_or(0);
            whole.truncate(keep);
        }
        Ok(1) => whole.extend(bytes(input, 40)),
        _ => {}
    }
    whole
}

/// One packet of the library's own, of a few messages of any honest length, and
/// then spoiled.
fn spoiled_packet(input: &mut Unstructured<'_>) -> Vec<u8> {
    let mut maker = RenetClient::new(connection_config());
    maker.set_connected();
    for _ in 0..input.int_in_range(1..=4).unwrap_or(1) {
        let channel = *input
            .choose(&[CHANNEL_SYSTEM, CHANNEL_POSITION])
            .unwrap_or(&CHANNEL_SYSTEM);
        let longest = if channel == CHANNEL_SYSTEM { 2_400 } else { 60 };
        let len = input.int_in_range(1..=longest).unwrap_or(1);
        maker.send_message(channel, vec![5u8; len]);
    }
    let packets = maker.get_packets_to_send();
    let packet = input.choose(&packets).cloned().unwrap_or_default();
    spoiled(input, packet)
}

/// A packet written field by field the way the library writes one, most fields
/// likely and any of them possibly not.
fn made_up_packet(input: &mut Unstructured<'_>, count: &mut Count) -> arbitrary::Result<Vec<u8>> {
    let kind = *input.choose(&[0u8, 0, 0, 0, 1, 2, 2, 2, 2, 3, 4, 4, 5, 0xFF])?;
    let mut packet = vec![kind];
    let sequence = next(input, &mut count.sequence)?;
    write_number(input, &mut packet, sequence)?;
    let right = u8::from(kind % 2 == 1);
    match kind {
        0 | 1 => {
            packet.push(if input.ratio(15, 16)? {
                right
            } else {
                input.arbitrary()?
            });
            let messages = input.int_in_range(0..=6u16)?;
            let said = if input.ratio(31, 32)? {
                messages
            } else {
                input.arbitrary()?
            };
            packet.extend(said.to_be_bytes());
            for _ in 0..messages {
                if kind == 0 {
                    let id = next(input, &mut count.message)?;
                    write_number(input, &mut packet, id)?;
                }
                let shortest = u8::from(input.ratio(31, 32)?);
                let body = vec![1u8; input.int_in_range(shortest..=30)?.into()];
                let len = if input.ratio(31, 32)? {
                    body.len() as u64
                } else {
                    likely(input, 40)?
                };
                write_number(input, &mut packet, len)?;
                packet.extend(body);
            }
        }
        2 | 3 => {
            packet.push(if input.ratio(15, 16)? {
                right
            } else {
                input.arbitrary()?
            });
            // Both slices of the message that is next, as a rule; now and then
            // one of another, or a number of its own.
            let message = if input.ratio(7, 8)? {
                count.message
            } else {
                likely(input, 6)?
            };
            write_number(input, &mut packet, message)?;
            let index = if input.ratio(15, 16)? {
                input.int_in_range(0..=1)?
            } else {
                likely(input, 3)?
            };
            write_number(input, &mut packet, index)?;
            let slices = if input.ratio(15, 16)? {
                2
            } else {
                likely(input, 5)?
            };
            write_number(input, &mut packet, slices)?;
            if index == 1 && input.arbitrary()? {
                count.message += 1;
            }
            let len = if index == 0 && input.ratio(15, 16)? {
                1200
            } else {
                input.int_in_range(1..=1201usize)?
            };
            write_number(input, &mut packet, len as u64)?;
            packet.resize(packet.len() + len, 9);
        }
        4 => {
            let end = likely(input, 60)?;
            write_number(input, &mut packet, end)?;
            let size = likely(input, end.min(10))?;
            write_number(input, &mut packet, size)?;
            let ranges = input.int_in_range(0..=20u64)?;
            let said = if input.ratio(7, 8)? {
                ranges
            } else {
                likely(input, 40)?
            };
            write_number(input, &mut packet, said)?;
            for _ in 0..2 * ranges {
                let n = likely(input, 4)?;
                write_number(input, &mut packet, n)?;
            }
        }
        _ => packet.extend(bytes(input, 40)),
    }
    // What a session seals is no longer than this.
    packet.truncate(1300);
    Ok(packet)
}

/// A number up to `usual` most of the time, else any the wire can carry.
fn likely(input: &mut Unstructured<'_>, usual: u64) -> arbitrary::Result<u64> {
    if input.ratio(7, 8)? {
        input.int_in_range(0..=usual)
    } else {
        const MOST: u64 = (1 << 62) - 1;
        Ok(*input.choose(&[usual + 1, 63, 64, 1_000_000, 1 << 32, MOST - 1, MOST])?)
    }
}

/// Writes a number as the library does, now and then in more bytes than it
/// needs, which reads the same.
fn write_number(
    input: &mut Unstructured<'_>,
    packet: &mut Vec<u8>,
    number: u64,
) -> arbitrary::Result<()> {
    let least = match number {
        0..=0x3F => 0u8,
        0x40..=0x3FFF => 1,
        0x4000..=0x3FFF_FFFF => 2,
        _ => 3,
    };
    let size = if input.ratio(15, 16)? {
        least
    } else {
        input.int_in_range(least..=3)?
    };
    let len = 1usize << size;
    let mut written = number.to_be_bytes()[8 - len..].to_vec();
    written[0] |= size << 6;
    packet.extend(written);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chacha20poly1305::{AeadInPlace, ChaCha20Poly1305, KeyInit};
    use protocol::world::{ChatChannel, ClientWorldMsg};

    /// Somebody at the door who writes their own handshake: one token, used
    /// from an address of its own.
    struct Knocker {
        socket: UdpSocket,
        token: ConnectToken,
    }

    impl Knocker {
        /// The character `id`, of an account that has no other.
        fn new(id: ClientId, world: SocketAddr) -> Self {
            Self::of(id as i64, id, world)
        }

        /// The character `id` of `account`.
        fn of(account: i64, id: ClientId, world: SocketAddr) -> Self {
            let user_data = crate::world::packed(account, false, id);
            let token = ConnectToken::generate(
                START,
                WORLD_PROTOCOL_ID,
                30,
                id,
                15,
                vec![world],
                Some(&user_data),
                &KEY,
            )
            .expect("a token");
            Self {
                socket: loopback(),
                token,
            }
        }

        /// The request that opens a session, the token's own words.
        fn knock(&self, world: SocketAddr) {
            let mut datagram = vec![0u8];
            datagram.extend(self.token.version_info);
            datagram.extend(self.token.protocol_id.to_le_bytes());
            datagram.extend(self.token.expire_timestamp.to_le_bytes());
            datagram.extend(self.token.xnonce);
            datagram.extend(self.token.private_data);
            self.socket.send_to(&datagram, world).expect("send");
        }

        /// The challenge the world answered with, sealed so that only the
        /// world can read it: whose it is does not show.
        fn challenge(&self) -> Vec<u8> {
            let mut buffer = [0u8; 1400];
            let (len, _) = self.socket.recv_from(&mut buffer).expect("a challenge");
            let head = buffer[0];
            assert_eq!(head & 0x0F, 2, "a challenge");
            let sequence_len = usize::from(head >> 4);
            let mut sequence = [0u8; 8];
            sequence[..sequence_len].copy_from_slice(&buffer[1..1 + sequence_len]);
            let mut body = buffer[1 + sequence_len..len].to_vec();
            ChaCha20Poly1305::new(&self.token.server_to_client_key.into())
                .decrypt_in_place(&nonce(sequence).into(), &bound_in(head), &mut body)
                .expect("the world's own seal");
            body
        }

        /// Answers with `challenge`, whoever it was given to.
        fn answer(&self, challenge: &[u8], world: SocketAddr) {
            let head = 3u8;
            let mut body = challenge.to_vec();
            ChaCha20Poly1305::new(&self.token.client_to_server_key.into())
                .encrypt_in_place(&nonce([0; 8]).into(), &bound_in(head), &mut body)
                .expect("sealed");
            let mut datagram = vec![head];
            datagram.extend(body);
            self.socket.send_to(&datagram, world).expect("send");
        }
    }

    fn nonce(sequence: [u8; 8]) -> [u8; 12] {
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&sequence);
        nonce
    }

    /// What the library seals a packet to besides its body.
    fn bound_in(head: u8) -> Vec<u8> {
        let mut aad = b"NETCODE 1.02\0".to_vec();
        aad.extend(WORLD_PROTOCOL_ID.to_le_bytes());
        aad.push(head);
        aad
    }

    /// With a challenge recorded from another character of theirs, one player
    /// answered for this one at every door at once, and held every place in
    /// the world: nobody else could log in for as long as one of them was kept
    /// alive. Now whoever answers with another's is shown the door.
    #[test]
    fn one_character_never_holds_every_place() {
        let mut world = World::new();
        let spare = Knocker::new(100, world.at);
        spare.knock(world.at);
        world.turn();
        let recorded = spare.challenge();

        let doors: Vec<Knocker> = (0..PLACES).map(|_| Knocker::new(5, world.at)).collect();
        for door in &doors {
            door.knock(world.at);
        }
        world.turn();
        for door in &doors {
            door.answer(&recorded, world.at);
        }
        world.turn();
        assert!(!world.server.is_connected(5));

        // Whoever comes next is let in, and stays.
        let mut honest = world.log_in(1);
        for _ in 0..4 {
            honest.turn();
            world.turn();
        }
        assert!(honest.netcode.is_connected() && world.server.is_connected(1));
    }

    /// What the library says of a character it says of the first place it has:
    /// behind an honest login of its own, a second and a third let in with
    /// another's challenge went unseen, by the world as well, which hears of
    /// nobody twice. They stayed when the honest one had gone, and nothing
    /// could put them out (found by the third review, 2026-12-31).
    #[test]
    fn no_place_is_had_behind_an_honest_login() {
        let mut world = World::new();
        let spare = Knocker::new(100, world.at);
        let doors: Vec<Knocker> = (0..3).map(|_| Knocker::new(5, world.at)).collect();
        for door in doors.iter().chain([&spare]) {
            door.knock(world.at);
        }
        world.turn();
        let recorded = spare.challenge();
        doors[0].answer(&doors[0].challenge(), world.at);
        world.turn();
        assert_eq!(world.transport.places(), [5]);
        for door in &doors[1..] {
            door.answer(&recorded, world.at);
            world.turn();
            let places = world.transport.places();
            assert!(places.is_empty(), "{places:?}");
        }
    }

    /// The characters of one account, each let in by a challenge given to
    /// somebody of another, would be counted as those others', and the account
    /// have as many places as it has characters.
    #[test]
    fn no_account_hides_behind_the_challenges_of_others() {
        let mut world = World::new();
        let theirs: Vec<Knocker> = (0..8).map(|n| Knocker::of(1, 10 + n, world.at)).collect();
        let others: Vec<Knocker> = (0..8).map(|n| Knocker::new(100 + n, world.at)).collect();
        for door in theirs.iter().chain(&others) {
            door.knock(world.at);
        }
        world.turn();
        for (door, other) in theirs.iter().zip(&others) {
            door.answer(&other.challenge(), world.at);
        }
        world.turn();
        let let_in = world.transport.places();
        assert!(let_in.is_empty(), "{let_in:?}");
    }

    /// A character at two doors, each answered with the challenge it was given
    /// there, has one place: the library asks for itself, now that it is asked
    /// about the character the place is for.
    #[test]
    fn a_character_holds_one_place_whatever_door_it_comes_to() {
        let mut world = World::new();
        let doors = [Knocker::new(5, world.at), Knocker::new(5, world.at)];
        for door in &doors {
            door.knock(world.at);
        }
        world.turn();
        for door in &doors {
            door.answer(&door.challenge(), world.at);
            world.turn();
        }
        assert_eq!(world.transport.places(), [5], "one is anybody's right");
        assert!(world.transport.user_data(5).is_some());
        // And the ones the other door goes on asking for are not.
        for _ in 0..3 {
            doors[1].knock(world.at);
            world.turn();
        }
        assert_eq!(world.transport.places(), [5]);
    }

    /// A session has so many packets read for each tick gone by, and somebody
    /// who sends more takes nothing from anybody else's.
    #[test]
    fn a_session_has_its_share_of_a_tick_and_no_more() {
        const SENT: usize = 300;
        let share = crate::world::transport::PACKETS_PER_SESSION as usize;
        // Behind a tick that was held up there are that many ticks' packets.
        for (held_up_for, read) in [(TICK_DT, share), (TICK_DT * 2, SENT)] {
            let mut world = World::new();
            world.transport.read_for(Duration::from_secs(5));
            let mut witness = world.log_in(1);
            let mut flooder = world.log_in(2);
            world.heard.clear();
            // Moves, as far as the libraries can tell: what nothing waits for.
            for sequence in 0..SENT {
                let mut packet = vec![1u8];
                packet.extend(((sequence as u16) | 0x4000).to_be_bytes());
                packet.push(CHANNEL_POSITION);
                packet.extend([0, 1, 1, 9]);
                flooder.send(&packet);
            }
            witness.renet.send_message(CHANNEL_SYSTEM, vec![1u8, 2, 3]);
            witness.turn();
            world.turn_after(held_up_for);
            let from = |id| world.heard.iter().filter(|(who, _)| *who == id).count();
            assert_eq!(from(2), read, "after {held_up_for:?}");
            assert_eq!(from(1), 1, "the other player is heard in the same tick");
            assert!(world.server.is_connected(2), "too many is not a crime");
        }
    }

    /// Whoever is let in is heard from once they know that they are.
    #[test]
    fn a_login_is_heard_from_once_it_knows() {
        let mut world = World::new();
        let mut peer = Peer::new(1, world.at);
        peer.says(vec![1]);
        let mut let_in_before_it_knew = false;
        for _ in 0..12 {
            peer.turn();
            world.turn();
            let_in_before_it_knew |= world.server.is_connected(1) && !world.transport.heard_from(1);
            if world.transport.heard_from(1) {
                break;
            }
        }
        assert!(let_in_before_it_knew && world.transport.heard_from(1));
        world.turn();
        assert!(!world.transport.heard_from(1), "this tick, and not once");
    }

    /// A tell to a name as long as the line lets it be, in the longest letters
    /// there are: the longest message an honest client can make. It goes in
    /// two slices, and it arrives.
    #[test]
    fn the_longest_line_a_player_can_send_arrives_whole() {
        let longest = "\u{10FFFF}".repeat(crate::world::handlers::MAX_CHAT_CHARS);
        let said = ClientWorldMsg::Chat {
            channel: ChatChannel::Tell,
            text: longest.clone(),
            target_name: Some(longest),
        };
        let bytes =
            bincode::serde::encode_to_vec(&said, bincode::config::standard()).expect("encode");
        assert!(
            bytes.len() > 1_200 && bytes.len() < 2_400,
            "{}",
            bytes.len()
        );
        let mut world = World::new();
        let mut speaker = world.log_in(1);
        speaker.renet.send_message(CHANNEL_SYSTEM, bytes.clone());
        for _ in 0..4 {
            speaker.turn();
            world.turn();
        }
        assert!(world.server.is_connected(1));
        assert_eq!(world.heard, vec![(1, bytes)]);
    }
}
