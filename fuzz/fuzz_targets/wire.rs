//! Random datagrams and packets through the world's real socket
//! (`world::fuzzing::wire`), from a stranger, from somebody half way through
//! logging in and from a logged-in client with the network library taken off
//! it. A panic inside a library the world leans on, or an honest player who is
//! not heard at the end, is a way for one modified client to end the game for
//! everybody.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    projectdawn_server::world::fuzzing::wire(data);
});
