//! A sitting at the banker built from the fuzzer's bytes: a character's bags,
//! hand and both vaults, then moves, destroys and ticks of bank intents (any
//! slot numbers, any location strings) through the real item-vault step
//! (`world::fuzzing::bank_sitting`). After every step nothing may have been
//! made or lost, every changed store must be marked for saving, and the ledger
//! rows must say exactly what crossed. A panic is a dupe, a loss, or a crash
//! any client beside a banker could trigger.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    projectdawn_server::world::fuzzing::bank_sitting(data);
});
