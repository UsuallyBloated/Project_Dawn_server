# Fuzz targets

`cargo fuzz` runs a target for as long as you let it, feeding it millions of
generated inputs and keeping the ones that reach new code. Here each input is
a client message handled by the server's real message handler, the code the
2026-10-23 chat crash lived in. A panic is the finding: it is a bug any client
could trigger (the server drops that player since 2026-11-02; before that it
went down for everyone).

| Target | Input |
|---|---|
| `handle_arbitrary` | A well-formed message of any type, built from the bytes. The useful one. |
| `decode_and_handle` | Raw bytes as they arrive on the wire, decoded first. Mostly exercises the decoder. |
| `bank_sitting` | A character at the banker (bags, hand, both vaults) and a run of moves, destroys and bank intents, through the real item-vault step. |
| `walk` | A small ground with solids on it, half the time partly under water, and a GM stood there, then ticks of the real movement step and the breath step under Moves, silences, flight, flings, deaths and dropped links. |

The first two look for panics in the message handler, which only queues most
intents. `bank_sitting` goes where a bank intent is applied
(`tick/banking.rs`) and holds every step to rules of its own: no item made or
lost, every changed store marked for saving, the ledger rows exactly what
crossed into and out of each vault, and each vault what a save and a load of
it give back. A failure there is a dupe or a loss, not only a crash.

`walk` goes where a Move is taken (`tick/movement.rs`) and holds every tick
to the rules of where a body may be: on the plate it stood on, on or above
the ground, out of every solid, no faster than a run, up no face and down
none unhurt, the dead still, a flier inside its speed and under its
ceiling, and a fall costing exactly what its height costs unless water at
least two metres deep takes it. In the water: between the bed and the
floating height, no faster than its Swimming skill's share of a run, out only
onto ground a walker could step onto, its air used with its head under and
never otherwise, and the drowning 10 and doubling every two seconds. A failure
there is a way off the map, through a wall, up a cliff, out of a fall, across
the top of a lake or through a dive on one breath.

The entry points are `crates/projectdawn-server/src/world/fuzzing.rs`, built
only with the server's `fuzzing` feature, so none of it reaches the deployed
server. The same code runs as short seeded soaks in every `cargo test`
(`random_client_messages_never_panic_the_handler`,
`random_bank_sittings_never_make_or_lose_an_item`,
`random_walks_never_break_the_rules_of_where_a_body_may_be`); this folder is
the long, coverage-guided version.

## Running

Needs the nightly toolchain and `cargo-fuzz`:

```
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
```

Then, from the repository root (not this folder):

```
cargo +nightly fuzz run handle_arbitrary -- -max_total_time=600
```

`-max_total_time` is in seconds; leave it off to run until Ctrl-C. A crash
stops the run and saves its input under `fuzz/artifacts/handle_arbitrary/`;
`cargo +nightly fuzz run handle_arbitrary <that file>` replays it.

**Linux (the R720 or WSL) runs it as is.** On Windows the build needs the
64-bit AddressSanitizer runtime, which comes with Visual Studio's "C++
AddressSanitizer" component (the Visual Studio Installer, Individual
components). Without it the link fails on `clang_rt.asan_dynamic_runtime_thunk`;
`--sanitizer none` does not help on Windows (the coverage counters do not
link). The server forbids unsafe code, so the sanitizer itself finds nothing
extra here: the run is looking for panics.

`target/`, `corpus/` and `artifacts/` are not committed.
