# nRF52840 RNG overwrite check

The inspected alternatives included RP2350 TRNG, which is not declared in its chip descriptor, and CH32V003 SPI CRC, which the descriptor explicitly says is not modelled. This slice instead repairs a defined nRF52840 RNG behavior through an existing peripheral and firmware path.

Nordic's [RNG specification](https://docs.nordicsemi.com/r/bundle/ps_nrf52840/page/rng.html) says the generator continuously writes new bytes to VALUE while running and software may miss bytes even when EVENTS_VALRDY is still set. The test measures this one behavior: the first value is sampled, the event is left set, and firmware waits for a different value. A separate ELF triggers STOP before waiting and must fail the same acceptance assertion. Since bytes can repeat on real hardware, the check waits for a change rather than demanding two consecutive distinct bytes. This bounded test is a model regression, not a statistical qualification of physical silicon.

The MIT-licensed [Renode platform](https://github.com/renode/renode/blob/master/platforms/cpus/nrf52840.repl) maps RNG at the same address. Its [RNG implementation](https://github.com/renode/renode-infrastructure/blob/0de9a4b8d1f62f89c0e2adce23b16634eb50daeb/src/Emulator/Peripherals/Peripherals/Miscellaneous/NRF52840_RNG.cs) supplies random bytes on reads while started, with different event/stop behavior. This is a source comparison; this fixture does not establish a Renode runtime differential.

The model uses a reproducible xorshift byte every 64 simulated cycles; it is not entropy or cryptographic randomness. Startup delay, variable sample time, bias correction's timing effect, and physical distribution are outside this slice. Firmware depending on a particular random byte sequence can change when bytes are missed. Coarse simulator time batching may delay firmware observation of a generation event.

From the repository root, with GNU Arm Embedded and Rust installed:

```sh
mkdir -p target
arm-none-eabi-gcc -mcpu=cortex-m4 -mthumb -Os -nostdlib -Wl,--build-id=none -T crates/core/tests/fixtures/nrf52_rng/link.ld crates/core/tests/fixtures/nrf52_rng/main.c -o target/nrf52-rng-positive.elf
arm-none-eabi-gcc -mcpu=cortex-m4 -mthumb -Os -nostdlib -Wl,--build-id=none -DNEGATIVE_CONTROL -T crates/core/tests/fixtures/nrf52_rng/link.ld crates/core/tests/fixtures/nrf52_rng/main.c -o target/nrf52-rng-stop.elf
export NRF52_RNG_POSITIVE_ELF="$PWD/target/nrf52-rng-positive.elf"
export NRF52_RNG_STOP_ELF="$PWD/target/nrf52-rng-stop.elf"
cargo test --locked -p labwired-core --test nrf52_rng_firmware -- --include-ignored --nocapture
cargo test --locked -p labwired-core --features event-scheduler,jit-framework,flex-script --test nrf52_rng_firmware -- --include-ignored --nocapture
```

Both commands assert the positive result `0x600dcafe` and that the STOP control fails the overwrite criterion specifically with `0xbad00003`. A boot failure, timeout, or any other result fails the harness. The firmware writes its result at RAM address `0x2003ff00`. The other tests compare stepped and batched peripheral time and exercise the VALRDY-to-STOP shortcut. The PR CI job builds both ELFs and runs both configurations.

The original pre-fix model returned `0xbad00003` for the positive firmware. This measures one specified overwrite behavior, not chip-wide parity; it does not compare timing, entropy, or run Renode or physical hardware.
