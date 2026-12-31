//! The world's UDP socket. Every datagram that comes off the network, from
//! whoever sent it, is looked at here before the libraries under the world
//! read it: `renetcode` (the signed and sealed sessions) and `renet` (channels,
//! acks, resends).
//!
//! It is `renet_netcode::NetcodeServerTransport` (2.0.0) with four rules of
//! our own in front:
//!
//! 1. **Nothing an honest client could not have sent goes any further.** The
//!    libraries take some numbers from the wire on trust. A sequence number
//!    said to be nine bytes long, a datagram too short for its own seal and a
//!    slice that calls itself the sixth of two each reached past the end of a
//!    buffer inside them, and a panic there is a panic of the world loop: one
//!    datagram of eighteen bytes ended the game for everybody, and the first
//!    two needed no account, only a player's address to write on the envelope
//!    (found 2026-12-31, in 2.0.0 and in the libraries' source as it stood that
//!    day; `tests/world/wire.rs` sends all three). `well_formed` is asked of
//!    every datagram and `honest_packet` of every packet a session unseals.
//! 2. **A tick reads for so long and no longer** (`READ_FOR`), and so many
//!    packets of one session (`PACKETS_PER_SESSION`). The library reads until
//!    the socket is empty, which somebody sending faster than it reads can put
//!    off for good.
//! 3. **A character holds one place, and an account a few** (`own_places`).
//!    The library gives a login's place to one half of its handshake and asks
//!    whether it is connected already of the other, so one modified client with
//!    two characters could take every place there is for one of them, and
//!    nobody else could log in.
//! 4. **A panic in the libraries costs what caused it, not the world**
//!    (`contained`), as one in a message's handler does
//!    (`tick/intake.rs::handle_batch`). The first rule leaves none that we know
//!    of, and the tests below look for more; this is for the one they miss.

use super::{CHANNEL_POSITION, CHANNEL_SYSTEM, CONNECT_TOKEN_EXPIRE_SECS, TICK_DT};
use renet::{ClientId, RenetServer};
use renetcode::{
    NetcodeServer, ServerConfig, ServerResult, NETCODE_MAX_PACKET_BYTES, NETCODE_USER_DATA_BYTES,
};
use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How long of a tick may go to reading the socket: what has come by then is
/// read, and the rest waits for the next tick in the operating system's buffer.
/// A full world's own packets are read in a millisecond or two.
///
/// By the clock and not by a count of datagrams. What is left waiting stands in
/// front of what honest players send next, and once the buffer is full theirs is
/// lost, so as much is read as the tick can spare: a count that is safe for the
/// dearest datagrams there are would stop far too soon at the cheapest, and
/// anybody can send those, by the hundred thousand a second.
const READ_FOR: Duration = Duration::from_millis(15);

/// How many datagrams are read between two looks at the clock.
const READ_AT_ONCE: usize = 64;

/// The most places one account holds at once. A player has one character in the
/// world, so an honest account comes to two: the session of a game that crashed,
/// which the world has not missed yet, and the new one, which is told to wait.
const PLACES_AN_ACCOUNT: usize = 3;

/// The most packets read from one session for each tick that has gone by. The
/// rest are lost, as a network loses them, and what matters among them is sent
/// again. A game drawing a thousand frames a second sends a hundred; a modified
/// client can send packets that take renet a hundred times as long to read as a
/// Move, and this many of them are two or three milliseconds.
///
/// For each tick gone by and not for each reading: behind a tick that was held
/// up for seconds an honest player has as many seconds' packets waiting, and
/// the last of them, the first to be lost, may be that they have quit.
pub(in crate::world) const PACKETS_PER_SESSION: u32 = 256;

/// The bytes that seal a datagram (its Poly1305 tag).
const SEAL: usize = 16;

/// The longest message renet puts whole in a packet. A longer one goes in
/// slices of this size.
const SLICE: usize = 1200;

/// renet's kinds of packet, by their first byte. The fifth, a slice of a
/// message nobody resends (3), is no client's: a Move is a few bytes long.
const WHOLE_RELIABLE: u8 = 0;
const WHOLE_UNRELIABLE: u8 = 1;
const SLICE_RELIABLE: u8 = 2;
const ARRIVED: u8 = 4;

/// The most stretches a list of what has arrived is in. renet keeps sixty-four
/// and lets a few more stand while packets come out of order; each is looked up
/// in the record of what was sent.
const STRETCHES: u64 = 256;

/// The most Moves in one packet. One is sent twenty times a second, so there
/// are two or three behind a stutter.
const MOVES_IN_A_PACKET: u16 = 16;

/// Whether a datagram's head can be read at all: its sequence number no longer
/// than a number is, and the seal it must end in there to be broken. The
/// request that opens a session has neither, and is read field by field.
fn well_formed(datagram: &[u8]) -> bool {
    let Some(&head) = datagram.first() else {
        return false;
    };
    if head & 0x0F == 0 {
        return true;
    }
    let sequence = usize::from(head >> 4);
    if sequence > 8 || datagram.len() < 1 + sequence + SEAL {
        return false;
    }
    // A session counts its datagrams from nothing. One that says it is past
    // half of all the numbers there are would be added to and wrap round.
    sequence < 8 || datagram[8] < 0x80
}

/// Whether a session's packet is one renet makes from the messages an honest
/// client sends: whole messages, none of them empty, each kind of packet on
/// its own channel; one message in two slices; or a list of what has arrived.
///
/// Two slices and never any other number, for three reasons. No honest message
/// is longer: a tell whose name and whose text are each as long as the chat
/// line lets them be, in the longest letters, is under 2,100 bytes. A message
/// that is always in two can never be told of a third. And renet keeps the
/// first slice's word for how many there are and believes each later one's
/// for itself, so any rule that let the number vary would have to remember it.
///
/// An empty message is no client's either (the shortest says which it is), and
/// renet does not count one against the memory it allows a client: they could
/// be piled up behind a gap for as long as the connection lasted.
fn honest_packet(packet: &[u8]) -> bool {
    // A packet that ends in the middle of a field is not one either.
    read_packet(Reader(packet)).unwrap_or(false)
}

/// `honest_packet`, field by field; `None` where the packet ends too soon.
fn read_packet(mut packet: Reader<'_>) -> Option<bool> {
    let kind = packet.byte()?;
    let channel = match kind {
        WHOLE_RELIABLE | SLICE_RELIABLE => CHANNEL_SYSTEM,
        WHOLE_UNRELIABLE => CHANNEL_POSITION,
        ARRIVED => {
            // The packet's own number, then the last stretch (its end and its
            // length) and how many more there are. renet checks each of them
            // as it reads it, but not how many it is told of.
            let (_sequence, _end, _length) = (packet.number()?, packet.number()?, packet.number()?);
            return Some(packet.number()? < STRETCHES);
        }
        _ => return Some(false),
    };
    let _sequence = packet.number()?;
    if packet.byte()? != channel {
        return Some(false);
    }
    if kind == SLICE_RELIABLE {
        let _message = packet.number()?;
        let index = packet.number()?;
        let slices = packet.number()?;
        let len = packet.length()?;
        packet.skip(len)?;
        let full = if index == 0 {
            len == SLICE
        } else {
            len <= SLICE
        };
        return Some(slices == 2 && index < 2 && len > 0 && full && packet.0.is_empty());
    }
    let messages = u16::from_be_bytes([packet.byte()?, packet.byte()?]);
    if kind == WHOLE_UNRELIABLE && messages > MOVES_IN_A_PACKET {
        return Some(false);
    }
    for _ in 0..messages {
        if kind == WHOLE_RELIABLE {
            let _message = packet.number()?;
        }
        let len = packet.length()?;
        if len == 0 {
            return Some(false);
        }
        packet.skip(len)?;
    }
    Some(packet.0.is_empty())
}

/// What is left of a packet being read.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    /// A number as renet writes them (QUIC's variable-length integer): the top
    /// two bits of the first byte say whether it is one, two, four or eight
    /// bytes long.
    fn number(&mut self) -> Option<u64> {
        let first = self.byte()?;
        let mut number = u64::from(first & 0x3F);
        for _ in 1..(1u8 << (first >> 6)) {
            number = number << 8 | u64::from(self.byte()?);
        }
        Some(number)
    }

    fn length(&mut self) -> Option<usize> {
        usize::try_from(self.number()?).ok()
    }

    fn skip(&mut self, bytes: usize) -> Option<()> {
        self.0 = self.0.get(bytes..)?;
        Some(())
    }
}

/// Lets one of the libraries read something from the network, and answers
/// `None` if it panicked over it. What it was reading into stays as the panic
/// left it, which is safe: neither library holds a lock across a read, or has
/// unsafe code that counts on one being finished.
fn contained<R>(read: impl FnOnce() -> R) -> Option<R> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).ok()
}

/// Something the journal hears of once a minute, with how often it happened:
/// anybody at all can bring it about, as fast as they can send.
#[derive(Debug, Default)]
struct Told {
    count: u64,
    last: Option<Instant>,
}

impl Told {
    const EVERY: Duration = Duration::from_secs(60);

    /// It happened. How often since the last line, where one is due.
    fn again(&mut self) -> Option<u64> {
        let now = Instant::now();
        self.count += 1;
        if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) < Self::EVERY)
        {
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.count))
    }
}

/// What this transport has to say to the journal.
#[derive(Debug, Default)]
struct Journal {
    unread: Told,
    cheats: Told,
    crowds: Told,
    clock: Told,
}

/// The socket, the sessions behind it and the rules above.
#[derive(Debug)]
pub struct WorldTransport {
    socket: UdpSocket,
    netcode: NetcodeServer,
    buffer: [u8; NETCODE_MAX_PACKET_BYTES],
    /// When this was last updated. The sessions' clock is handed the time that
    /// has gone by and not the length of a tick: the world drops the ticks a
    /// stall ran past, and a clock that lost them would take every login's
    /// token for younger than it is, and keep a half-made login's place for as
    /// much longer.
    clock: Instant,
    /// How long of a tick may go to reading (`READ_FOR`, but for a test's).
    read_for: Duration,
    /// How many packets each session has had read this tick, and how many it
    /// may have (`PACKETS_PER_SESSION`).
    packets: HashMap<ClientId, u32>,
    share: u32,
    journal: Journal,
    /// How often one of the libraries has panicked over something from the
    /// network. Each time is logged as an error: it is a rule missing above.
    panics: u32,
}

impl WorldTransport {
    pub fn new(config: ServerConfig, socket: UdpSocket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            netcode: NetcodeServer::new(config),
            buffer: [0; NETCODE_MAX_PACKET_BYTES],
            clock: Instant::now(),
            read_for: READ_FOR,
            packets: HashMap::new(),
            share: PACKETS_PER_SESSION,
            journal: Journal::default(),
            panics: 0,
        })
    }

    /// For the wire soak, which holds this at none (world/fuzzing/wire.rs).
    #[cfg(any(test, feature = "fuzzing"))]
    pub(in crate::world) fn panics(&self) -> u32 {
        self.panics
    }

    /// For a test that is about how much is read and not how fast.
    #[cfg(test)]
    pub(in crate::world) fn read_for(&mut self, read_for: Duration) {
        self.read_for = read_for;
    }

    /// Whose every place is, one for each session however many of them are one
    /// character's: `RenetServer` knows of the first alone.
    #[cfg(test)]
    pub(in crate::world) fn places(&self) -> Vec<ClientId> {
        self.netcode.clients_id()
    }

    /// What the auth service packed into a connected client's token.
    pub fn user_data(&self, client_id: ClientId) -> Option<[u8; NETCODE_USER_DATA_BYTES]> {
        self.netcode.user_data(client_id)
    }

    /// Whether a packet of this client's session was read this tick. The first
    /// one says that they know they are connected: until then what is sent to
    /// them is thrown away at their end.
    pub fn heard_from(&self, client_id: ClientId) -> bool {
        self.packets.contains_key(&client_id)
    }

    /// A tick of the network: reads what has come (`READ_FOR`), then keeps the
    /// sessions alive and closes the ones that have gone quiet or been
    /// disconnected.
    pub fn update(&mut self, server: &mut RenetServer) -> io::Result<()> {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.clock);
        self.clock = now;
        self.compare_clocks();
        self.advance(elapsed, server)
    }

    /// A login's token is good until a moment read off this machine's clock,
    /// and the sessions count on from where that clock stood at the start. One
    /// that was fast then and has been put right since takes as much off every
    /// token's half minute, and past that nobody can log in. The two run at the
    /// same pace from then on, so only a restart mends it: said, because
    /// nothing else would say it.
    fn compare_clocks(&mut self) {
        let Ok(clock) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        let ahead = self.netcode.current_time().saturating_sub(clock);
        if ahead > CLOCK_AHEAD && self.journal.clock.again().is_some() {
            let left = CONNECT_TOKEN_EXPIRE_SECS.saturating_sub(ahead.as_secs());
            tracing::error!(
                set_back_secs = ahead.as_secs(),
                a_login_has_secs = left,
                "this machine's clock was set back since the server started, and a login has so much less time (at 0 none gets in): restart the server"
            );
        }
    }

    /// `update`, with `elapsed` gone by.
    pub(in crate::world) fn advance(
        &mut self,
        elapsed: Duration,
        server: &mut RenetServer,
    ) -> io::Result<()> {
        self.netcode.update(elapsed);
        self.packets.clear();
        let ticks = (elapsed.as_secs_f32() / TICK_DT.as_secs_f32()).round();
        self.share = PACKETS_PER_SESSION.saturating_mul((ticks as u32).max(1));
        let mut failed = None;
        let began = Instant::now();
        'reading: loop {
            for _ in 0..READ_AT_ONCE {
                match self.socket.recv_from(&mut self.buffer) {
                    Ok((len, from)) => self.read(len, from, server),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break 'reading,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => break 'reading,
                    // Windows alone: a datagram of ours that reached nobody, and
                    // one too long for the buffer (Linux hands over its beginning,
                    // which no seal fits).
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
                    Err(e) if cfg!(windows) && e.raw_os_error() == Some(WSAEMSGSIZE) => {}
                    Err(e) => {
                        failed = Some(e);
                        break 'reading;
                    }
                }
            }
            if began.elapsed() >= self.read_for {
                break;
            }
        }
        for client_id in self.netcode.clients_id() {
            let result = self.netcode.update_client(client_id);
            carry_out(result, &self.socket, server);
        }
        for client_id in server.disconnections_id() {
            let result = self.netcode.disconnect(client_id);
            carry_out(result, &self.socket, server);
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// One datagram, from the buffer's first `len` bytes.
    fn read(&mut self, len: usize, from: SocketAddr, server: &mut RenetServer) {
        let Some(datagram) = self.buffer.get_mut(..len) else {
            return;
        };
        if !well_formed(datagram) {
            if let Some(datagrams) = self.journal.unread.again() {
                tracing::warn!(datagrams, last_from = %from, "datagrams no client makes were not read");
            }
            return;
        }
        let netcode = &mut self.netcode;
        let mut let_in = None;
        match contained(|| netcode.process_packet(from, datagram)) {
            Some(ServerResult::Payload { client_id, payload }) => {
                let read = self.packets.entry(client_id).or_default();
                if *read < self.share {
                    *read += 1;
                    if !take_packet(payload, client_id, server, &mut self.journal.cheats) {
                        self.panics += 1;
                    }
                }
            }
            Some(result) => {
                if let ServerResult::ClientConnected {
                    client_id,
                    user_data,
                    ..
                } = &result
                {
                    let_in = Some((*client_id, super::character_in(user_data)));
                }
                carry_out(result, &self.socket, server);
            }
            None => {
                self.panics += 1;
                tracing::error!(%from, len, "a datagram panicked the netcode library: it was dropped");
            }
        }
        if let Some((client_id, answered_for)) = let_in {
            self.own_places(client_id, answered_for, server);
        }
    }

    /// Keeps a login that has just been let in to the places that are its own:
    /// closes it, and every other session of its character, where it answered
    /// with a challenge that was given to another character (`answered_for`),
    /// or its account holds `PLACES_AN_ACCOUNT` without it.
    ///
    /// The place goes to the character the login's token names, and everything
    /// else is asked of the challenge it answers with: whether that character
    /// is connected already, and all that the token carried (`user_data`). A
    /// challenge answers for good and for anybody: with one recorded from
    /// another character of theirs, somebody could answer from sixty-three
    /// addresses with sixty-three tokens for this one, and hold every place for
    /// as long as one session was kept alive; and with a few of other accounts'
    /// no account's places were ever counted (found 2026-12-31). The two agree
    /// in every honest login, and then the library has asked the right question
    /// and the character has this place alone.
    ///
    /// `answered_for` is what came with this login, and not what the library
    /// answers for its character: that is what came with the first place the
    /// character has, which may be an honest one.
    ///
    /// The account's own places are asked here, in the datagram that takes one,
    /// and not when the world next looks at who has come: a login is read
    /// before the ones refused in the tick before it have gone, so an account
    /// with forty characters held forty places in every tick it cared to.
    fn own_places(
        &mut self,
        client_id: ClientId,
        answered_for: ClientId,
        server: &mut RenetServer,
    ) {
        let ids = self.netcode.clients_id();
        let anothers = answered_for != client_id;
        let account = self.account(client_id);
        let of_the_account = |id: &&ClientId| self.account(**id) == account;
        let crowd = ids.iter().filter(of_the_account).count() > PLACES_AN_ACCOUNT;
        if !anothers && !crowd {
            return;
        }
        if let Some(times) = self.journal.crowds.again() {
            tracing::warn!(
                client_id,
                answered_for,
                ?account,
                times,
                "a login answered with another character's challenge, or its account holds too many places: closed"
            );
        }
        while self.netcode.is_client_connected(client_id) {
            let result = self.netcode.disconnect(client_id);
            carry_out(result, &self.socket, server);
        }
    }

    /// The account a connected client's token was made for.
    fn account(&self, client_id: ClientId) -> Option<i64> {
        self.user_data(client_id)
            .map(|data| super::account_in(&data))
    }

    /// Sends every connected client what the tick queued for it.
    pub fn send_packets(&mut self, server: &mut RenetServer) {
        for client_id in server.clients_id() {
            let Ok(packets) = server.get_packets_to_send(client_id) else {
                continue;
            };
            for packet in packets {
                let sent = match self.netcode.generate_payload_packet(client_id, &packet) {
                    Ok((to, sealed)) => self.socket.send_to(sealed, to).is_ok(),
                    Err(_) => false,
                };
                // The rest of this client's packets would fare no better; what
                // matters among them is sent again by the library's own clock.
                if !sent {
                    break;
                }
            }
        }
    }

    /// Closes every session at once, each told so.
    pub fn disconnect_all(&mut self, server: &mut RenetServer) {
        for client_id in self.netcode.clients_id() {
            let result = self.netcode.disconnect(client_id);
            carry_out(result, &self.socket, server);
        }
    }
}

/// Windows's word for a datagram longer than the buffer it was read into.
const WSAEMSGSIZE: i32 = 10040;

/// How far the sessions' clock may run ahead of the machine's before the
/// journal is told (`compare_clocks`). A token is good for half a minute.
const CLOCK_AHEAD: Duration = Duration::from_secs(5);

/// Does what the netcode library made of a datagram that was no packet for the
/// world, or of a session's clock.
fn carry_out(result: ServerResult<'_, '_>, socket: &UdpSocket, server: &mut RenetServer) {
    let send = |packet: &[u8], to: SocketAddr| {
        if let Err(e) = socket.send_to(packet, to) {
            tracing::debug!(%to, error = %e, "a session packet was not sent");
        }
    };
    match result {
        ServerResult::None | ServerResult::Payload { .. } => {}
        ServerResult::PacketToSend { payload, addr } => send(payload, addr),
        ServerResult::ClientConnected {
            client_id,
            addr,
            payload,
            ..
        } => {
            server.add_connection(client_id);
            send(payload, addr);
        }
        ServerResult::ClientDisconnected {
            client_id,
            addr,
            payload,
        } => {
            server.remove_connection(client_id);
            if let Some(payload) = payload {
                send(payload, addr);
            }
        }
    }
}

/// Hands renet one packet from a client's session; `false` if renet panicked
/// over it. A client that sends a packet no honest client could make is
/// disconnected, and its body stays in the world as after any dropped link.
fn take_packet(
    packet: &[u8],
    client_id: ClientId,
    server: &mut RenetServer,
    cheats: &mut Told,
) -> bool {
    // Disconnected already this tick: whatever else it sent is nobody's.
    if !server.is_connected(client_id) {
        return true;
    }
    if !honest_packet(packet) {
        if let Some(times) = cheats.again() {
            tracing::warn!(
                client_id,
                kind = packet.first(),
                bytes = packet.len(),
                times,
                "a packet no client makes: its sender is disconnected"
            );
        }
        server.disconnect(client_id);
        return true;
    }
    let read = contained(|| server.process_packet_from(packet, client_id)).is_some();
    if !read {
        tracing::error!(
            client_id,
            bytes = packet.len(),
            "a packet panicked the network library: its sender is disconnected"
        );
        server.disconnect(client_id);
    }
    read
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_head_that_cannot_be_read_goes_no_further() {
        let sealed = |head: u8, rest: usize| {
            let mut d = vec![0u8; 1 + rest];
            d[0] = head;
            d
        };
        // Nothing at all; the request that opens a session, whatever its size.
        assert!(!well_formed(&[]));
        assert!(well_formed(&[0]) && well_formed(&[0; 1200]));
        // A sequence number of 0 to 8 bytes and a seal behind it.
        for sequence in 0..=8usize {
            let head = (sequence as u8) << 4 | 5;
            assert!(well_formed(&sealed(head, sequence + SEAL)), "{sequence}");
            assert!(
                !well_formed(&sealed(head, sequence + SEAL - 1)),
                "{sequence}"
            );
        }
        for sequence in 9..=15u8 {
            assert!(!well_formed(&sealed(sequence << 4 | 5, 1200)), "{sequence}");
        }
        // The last number a session could count to, and the one past it.
        let mut far = sealed(0x85, 8 + SEAL);
        far[1..9].copy_from_slice(&(u64::MAX / 2).to_le_bytes());
        assert!(well_formed(&far));
        far[1..9].copy_from_slice(&(u64::MAX / 2 + 1).to_le_bytes());
        assert!(!well_formed(&far));
    }

    /// Nothing the client's own library makes is refused, whatever the game
    /// gives it to send: messages of every length up to two slices, alone and in
    /// company, among them the packet of no messages that renet puts in front of
    /// one that just fits a packet by itself; Moves; and the lists of what has
    /// arrived, with as much lost and out of order on the way as may be.
    #[test]
    fn whatever_a_client_sends_is_let_through() {
        use crate::world::connection_config;
        use rand::{seq::SliceRandom, Rng, SeedableRng};
        const CLIENT: ClientId = 7;
        let mut rng = rand::rngs::StdRng::seed_from_u64(20_261_231);
        let mut server = RenetServer::new(connection_config());
        let mut client = server.new_local_client(CLIENT);
        let mut kinds = [0; 5];
        let mut empty = 0;
        let near_a_slice = 1_180..=1_220;
        let lengths = (1..=2_400).chain(near_a_slice).map(Some);
        for only in lengths.chain(std::iter::repeat_n(None, 2_000)) {
            for _ in 0..only.map_or(rng.gen_range(0..12), |_| 1) {
                let len = only.unwrap_or_else(|| match rng.gen_range(0..4) {
                    0 => rng.gen_range(1_190..1_210),
                    1 => rng.gen_range(1..2_400),
                    _ => rng.gen_range(1..60),
                });
                client.send_message(CHANNEL_SYSTEM, vec![7; len]);
            }
            for _ in 0..rng.gen_range(0..4) {
                client.send_message(CHANNEL_POSITION, vec![7; 23]);
            }
            server.send_message(CLIENT, CHANNEL_SYSTEM, vec![7; rng.gen_range(1..90)]);
            server.send_message(CLIENT, CHANNEL_POSITION, vec![7; 30]);
            for packet in client.get_packets_to_send() {
                assert!(
                    honest_packet(&packet),
                    "{only:?}: {:?}",
                    &packet[..packet.len().min(12)]
                );
                kinds[usize::from(packet[0])] += 1;
                empty += usize::from(packet[0] == WHOLE_RELIABLE && packet.ends_with(&[0, 0]));
                server.process_packet_from(&packet, CLIENT).expect("here");
            }
            assert!(server.is_connected(CLIENT));
            while server.receive_message(CLIENT, CHANNEL_SYSTEM).is_some() {}
            let mut back = server.get_packets_to_send(CLIENT).expect("here");
            back.shuffle(&mut rng);
            for packet in back {
                if rng.gen_bool(0.6) {
                    client.process_packet(&packet);
                }
            }
            while client.receive_message(CHANNEL_SYSTEM).is_some() {}
            let step = Duration::from_millis(50);
            client.update(step);
            server.update(step);
        }
        assert!(
            kinds[..3].iter().all(|n| *n > 1_000) && kinds[3] == 0 && kinds[4] > 1_000,
            "{kinds:?}"
        );
        assert!(
            empty > 0,
            "a packet of no messages is a packet like any other"
        );
    }

    /// However much is sent, a tick reads for as long as it may and goes on,
    /// and the rest is still there for the next one.
    #[test]
    fn a_tick_reads_for_so_long_and_no_longer() {
        use crate::world::fuzzing::wire::{loopback, World};
        const SENT: usize = READ_AT_ONCE * 3;
        let mut world = World::new();
        world.transport.read_for = Duration::ZERO;
        let stranger = loopback();
        for _ in 0..SENT {
            stranger.send_to(&[0xF5; 18], world.at).expect("sent");
        }
        // The first is told of by itself, and not counted again.
        for turns in 1..=3 {
            world.turn();
            assert_eq!(
                world.transport.journal.unread.count,
                (READ_AT_ONCE * turns - 1) as u64
            );
        }
        for _ in 0..SENT {
            stranger.send_to(&[0xF5; 18], world.at).expect("sent");
        }
        world.transport.read_for = Duration::from_secs(5);
        world.turn();
        assert_eq!(world.transport.journal.unread.count, (SENT * 2 - 1) as u64);
    }

    /// An account holds a few places and no more, in the very tick it asks for
    /// them: a login too many is closed before anybody else is refused for
    /// want of the place it took. Another account's are its own.
    #[test]
    fn an_account_holds_a_few_places_and_no_more() {
        use crate::world::fuzzing::wire::{Peer, World};
        let mut world = World::new();
        let mut crowd: Vec<Peer> = (1..=6).map(|id| Peer::of(id, 1, world.at)).collect();
        let mut others: Vec<Peer> = (11..=12)
            .map(|id| Peer::of(id, id as i64, world.at))
            .collect();
        for _ in 0..12 {
            for peer in crowd.iter_mut().chain(&mut others) {
                peer.turn();
            }
            world.turn();
            let held = |account| {
                let ids = world.transport.netcode.clients_id();
                ids.iter()
                    .filter(|id| world.transport.account(**id) == Some(account))
                    .count()
            };
            assert!(held(1) <= PLACES_AN_ACCOUNT, "{} at once", held(1));
        }
        let held = world.transport.netcode.clients_id().len();
        assert_eq!(held, PLACES_AN_ACCOUNT + others.len());
        assert!(others.iter().all(|p| p.netcode.is_connected()));
    }

    /// The sessions' clock keeps time with the machine's however late a tick
    /// comes, and the journal is told when it has run ahead, which refuses
    /// every login.
    #[test]
    fn the_sessions_keep_time() {
        use crate::world::fuzzing::wire::World;
        let clock = || SystemTime::now().duration_since(UNIX_EPOCH).expect("since");
        let hour = Duration::from_secs(3600);
        for (start, ahead) in [(clock() - hour, false), (clock() + hour, true)] {
            let mut world = World::begun_at(start);
            let stall = Duration::from_millis(120);
            std::thread::sleep(stall);
            world.transport.update(&mut world.server).expect("a tick");
            assert!(world.transport.netcode.current_time() >= start + stall);
            assert_eq!(world.transport.journal.clock.last.is_some(), ahead);
        }
    }

    /// Messages of `lens` bytes on `channel`, in one packet of `kind`.
    fn whole(kind: u8, channel: u8, lens: &[usize]) -> Vec<u8> {
        let mut p = vec![kind, 0, channel];
        p.extend((lens.len() as u16).to_be_bytes());
        for (id, &len) in lens.iter().enumerate() {
            if kind == WHOLE_RELIABLE {
                p.push(id as u8);
            }
            p.extend(((len as u16) | 0x4000).to_be_bytes());
            p.resize(p.len() + len, 7);
        }
        p
    }

    fn slice(channel: u8, index: u8, of: u8, len: usize) -> Vec<u8> {
        let mut p = vec![SLICE_RELIABLE, 0, channel, 0, index, of];
        p.extend(((len as u16) | 0x4000).to_be_bytes());
        p.resize(p.len() + len, 7);
        p
    }

    /// A list of what has arrived, in `stretches` of one packet each.
    fn arrived(stretches: u64) -> Vec<u8> {
        let number = |n: u64| ((n as u16) | 0x4000).to_be_bytes();
        let mut p = vec![ARRIVED, 0];
        p.extend(number(4_000));
        p.push(0);
        p.extend(number(stretches - 1));
        for _ in 1..stretches {
            p.extend([0, 0]);
        }
        p
    }

    #[test]
    fn a_packet_is_one_an_honest_client_makes_or_it_is_refused() {
        // Whole messages, each kind on its own channel, none of them empty.
        assert!(honest_packet(&whole(
            WHOLE_RELIABLE,
            CHANNEL_SYSTEM,
            &[1, 40, 1200]
        )));
        assert!(honest_packet(&whole(
            WHOLE_UNRELIABLE,
            CHANNEL_POSITION,
            &[21, 21]
        )));
        assert!(!honest_packet(&whole(
            WHOLE_RELIABLE,
            CHANNEL_POSITION,
            &[1]
        )));
        assert!(!honest_packet(&whole(
            WHOLE_UNRELIABLE,
            CHANNEL_SYSTEM,
            &[1]
        )));
        assert!(!honest_packet(&whole(
            WHOLE_RELIABLE,
            CHANNEL_SYSTEM,
            &[1, 0]
        )));
        // As many Moves as a stutter leaves, and one more.
        let most = usize::from(MOVES_IN_A_PACKET);
        let moves = |n| whole(WHOLE_UNRELIABLE, CHANNEL_POSITION, &vec![21; n]);
        assert!(honest_packet(&moves(most)) && !honest_packet(&moves(most + 1)));
        // One message in two slices, the first of them full.
        assert!(honest_packet(&slice(CHANNEL_SYSTEM, 0, 2, SLICE)));
        assert!(honest_packet(&slice(CHANNEL_SYSTEM, 1, 2, 1)));
        for (index, of, len) in [
            (0, 1, SLICE),
            (0, 3, SLICE),
            (2, 2, SLICE),
            (5, 2, SLICE),
            (0, 2, SLICE - 1),
            (1, 2, 0),
            (1, 2, SLICE + 1),
        ] {
            let p = slice(CHANNEL_SYSTEM, index, of, len);
            assert!(!honest_packet(&p), "slice {index} of {of}, {len} bytes");
        }
        assert!(!honest_packet(&slice(CHANNEL_POSITION, 0, 2, SLICE)));
        // What has arrived, in as many stretches as renet can come to.
        assert!(honest_packet(&arrived(1)) && honest_packet(&arrived(STRETCHES)));
        assert!(!honest_packet(&arrived(STRETCHES + 1)));
        // A slice nobody resends, a kind there is none of, and nothing.
        let mut unreliable = slice(CHANNEL_POSITION, 0, 2, SLICE);
        unreliable[0] = 3;
        assert!(!honest_packet(&unreliable));
        assert!(!honest_packet(&[5, 0, 0]) && !honest_packet(&[]));
        // Cut off anywhere, or with something behind it.
        let good = whole(WHOLE_RELIABLE, CHANNEL_SYSTEM, &[3, 5]);
        for end in 0..good.len() {
            assert!(!honest_packet(&good[..end]), "cut at {end}");
        }
        let longer = [&good[..], &[0]].concat();
        assert!(!honest_packet(&longer));
    }
}
