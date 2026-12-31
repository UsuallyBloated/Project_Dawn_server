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
//! 2. **A tick reads so many datagrams and no more** (`DATAGRAMS_PER_TICK`),
//!    and so many of them from one session (`PACKETS_PER_SESSION`). The
//!    library reads until the socket is empty, which somebody sending faster
//!    than it reads can put off for good.
//! 3. **A character holds one place** (`one_place_each`). The library asks
//!    whether a login's character is connected already of the wrong half of
//!    the handshake, so one modified client with two characters could take
//!    every place there is for one of them, and nobody else could log in.
//! 4. **A panic in the libraries costs what caused it, not the world**
//!    (`contained`), as one in a message's handler does
//!    (`tick/intake.rs::handle_batch`). The first rule leaves none that we know
//!    of, and the tests below look for more; this is for the one they miss.

use super::{CHANNEL_POSITION, CHANNEL_SYSTEM};
use renet::{ClientId, RenetServer};
use renetcode::{
    NetcodeServer, ServerConfig, ServerResult, NETCODE_MAX_PACKET_BYTES, NETCODE_USER_DATA_BYTES,
};
use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

/// The most datagrams read off the socket in one tick; the rest wait for the
/// next one in the operating system's buffer. A game client sends one or two a
/// frame, so this is a full world (`MAX_CLIENTS`) drawing six hundred frames a
/// second, and a flood of them costs the tick a few milliseconds.
pub const DATAGRAMS_PER_TICK: usize = 4096;

/// The most packets read from one session in a tick. The rest are lost, as a
/// network loses them, and what matters among them is sent again. A game
/// drawing a thousand frames a second sends a hundred; a modified client can
/// send packets that take renet a hundred times as long to read as a Move, and
/// this many of them are two or three milliseconds.
pub(in crate::world) const PACKETS_PER_SESSION: u16 = 256;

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

/// Datagrams that were not read, for the journal: told once a minute with how
/// many there were, since anybody at all can send them.
#[derive(Debug, Default)]
struct Unread {
    count: u64,
    told: Option<Instant>,
}

impl Unread {
    const TOLD_EVERY: Duration = Duration::from_secs(60);

    fn note(&mut self, from: SocketAddr, now: Instant) {
        self.count += 1;
        if self
            .told
            .is_some_and(|t| now.saturating_duration_since(t) < Self::TOLD_EVERY)
        {
            return;
        }
        self.told = Some(now);
        tracing::warn!(
            datagrams = std::mem::take(&mut self.count),
            last_from = %from,
            "datagrams no client makes were not read"
        );
    }
}

/// The socket, the sessions behind it and the rules above.
#[derive(Debug)]
pub struct WorldTransport {
    socket: UdpSocket,
    netcode: NetcodeServer,
    buffer: [u8; NETCODE_MAX_PACKET_BYTES],
    /// How many packets each session has had read this tick.
    packets: HashMap<ClientId, u16>,
    unread: Unread,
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
            packets: HashMap::new(),
            unread: Unread::default(),
            panics: 0,
        })
    }

    /// For the wire soak, which holds this at none (world/fuzzing/wire.rs).
    #[cfg(any(test, feature = "fuzzing"))]
    pub(in crate::world) fn panics(&self) -> u32 {
        self.panics
    }

    /// What the auth service packed into a connected client's token.
    pub fn user_data(&self, client_id: ClientId) -> Option<[u8; NETCODE_USER_DATA_BYTES]> {
        self.netcode.user_data(client_id)
    }

    /// Reads what has come, up to `DATAGRAMS_PER_TICK`, then keeps the sessions
    /// alive and closes the ones that have gone quiet or been disconnected.
    pub fn update(&mut self, elapsed: Duration, server: &mut RenetServer) -> io::Result<()> {
        self.netcode.update(elapsed);
        self.packets.clear();
        let mut failed = None;
        for _ in 0..DATAGRAMS_PER_TICK {
            match self.socket.recv_from(&mut self.buffer) {
                Ok((len, from)) => self.read(len, from, server),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => break,
                // Windows alone: a datagram of ours that reached nobody, and
                // one too long for the buffer (Linux hands over its beginning,
                // which no seal fits).
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
                Err(e) if cfg!(windows) && e.raw_os_error() == Some(WSAEMSGSIZE) => {}
                Err(e) => {
                    failed = Some(e);
                    break;
                }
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
            self.unread.note(from, Instant::now());
            return;
        }
        let netcode = &mut self.netcode;
        let mut let_in = None;
        match contained(|| netcode.process_packet(from, datagram)) {
            Some(ServerResult::Payload { client_id, payload }) => {
                let read = self.packets.entry(client_id).or_default();
                *read += 1;
                if *read > PACKETS_PER_SESSION {
                    *read = PACKETS_PER_SESSION;
                } else if !take_packet(payload, client_id, server) {
                    self.panics += 1;
                }
            }
            Some(result) => {
                if let ServerResult::ClientConnected { client_id, .. } = &result {
                    let_in = Some(*client_id);
                }
                carry_out(result, &self.socket, server);
            }
            None => {
                self.panics += 1;
                tracing::error!(%from, len, "a datagram panicked the netcode library: it was dropped");
            }
        }
        if let Some(client_id) = let_in {
            self.one_place_each(client_id, server);
        }
    }

    /// Closes every session of a character that has just come to hold more
    /// than one.
    ///
    /// The library refuses a login whose character is connected already, but
    /// it asks that of the challenge the login answers with, and the place
    /// goes to the login's own token. A challenge answers for good and for
    /// anybody: with one recorded from another character of theirs, somebody
    /// could answer it from sixty-three addresses with sixty-three tokens for
    /// this one, and hold every place for as long as one session was kept
    /// alive (found 2026-12-31). No honest login comes to a second session, so
    /// there is none here to spare; the tokens are the account's own, and so
    /// is what it loses by this.
    fn one_place_each(&mut self, client_id: ClientId, server: &mut RenetServer) {
        let ids = self.netcode.clients_id_iter();
        if ids.filter(|id| *id == client_id).count() < 2 {
            return;
        }
        tracing::warn!(%client_id, "one character came to hold two places at once: all its sessions are closed");
        while self.netcode.is_client_connected(client_id) {
            let result = self.netcode.disconnect(client_id);
            carry_out(result, &self.socket, server);
        }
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
fn take_packet(packet: &[u8], client_id: ClientId, server: &mut RenetServer) -> bool {
    // Disconnected already this tick: whatever else it sent is nobody's.
    if !server.is_connected(client_id) {
        return true;
    }
    if !honest_packet(packet) {
        tracing::warn!(%client_id, kind = packet.first(), bytes = packet.len(), "a packet no client makes: its sender is disconnected");
        server.disconnect(client_id);
        return true;
    }
    let read = contained(|| server.process_packet_from(packet, client_id)).is_some();
    if !read {
        tracing::error!(%client_id, bytes = packet.len(), "a packet panicked the network library: its sender is disconnected");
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
