# nRF52840 RNG overwrite check

The inspected alternatives included RP2350 TRNG, which is not declared in its chip descriptor, and CH32V003 SPI CRC, which the descriptor explicitly says is not modelled. This slice instead repairs a defined nRF52840 RNG behavior through an existing peripheral and firmware path.

Nordic's [RNG specification](https://docs.nordicsemi.com/r/bundle/ps_nrf52840/page/rng.html) says the generator continuously writes new bytes to VALUE while running and software may miss bytes even when EVENTS_VALRDY is still set. The test measures this one behavior: the first value is sampled, the event is left set, and firmware waits for a different value. A separate ELF triggers STOP before waiting and must fail the same acceptance assertion. Since bytes can repeat on real hardware, the check waits for a change rather than demanding two consecutive distinct bytes. This bounded test is a model regression, not a statistical qualification of physical silicon.

The MIT-licensed [Renode platform](https://github.com/renode/renode/blob/master/platforms/cpus/nrf52840.repl) maps RNG at the same address. Its [RNG implementation](https://github.com/renode/renode-infrastructure/blob/0de9a4b8d1f62f89c0e2adce23b16634eb50daeb/src/Emulator/Peripherals/Peripherals/Miscellaneous/NRF52840_RNG.cs) supplies random bytes on reads while started, with different event/stop behavior. This is a source comparison; this fixture does not establish a Renode runtime differential.

The model uses a reproducible xorshift byte every 64 simulated cycles; it is not entropy or cryptographic randomness. Startup delay, variable sample time, bias correction's timing effect, and physical distribution are outside this slice. Firmware depending on a particular random byte sequence can change when bytes are missed. Coarse simulator time batching may delay firmware observation of a generation event.

From the repository root, with GNU Arm Embedded and Rust installed, use the disk guard (25 GiB on `/`, 60 GiB on `/data`, checked before, during and after; all child builds run with two Cargo jobs, nice 19 and idle I/O priority):

```sh
./.parity-build-guard.sh arm-none-eabi-gcc -mcpu=cortex-m4 -mthumb -Os -nostdlib -Wl,--build-id=none -T crates/core/tests/fixtures/nrf52_rng/link.ld crates/core/tests/fixtures/nrf52_rng/main.c -o target/nrf52-rng-positive.elf
./.parity-build-guard.sh arm-none-eabi-gcc -mcpu=cortex-m4 -mthumb -Os -nostdlib -Wl,--build-id=none -DNEGATIVE_CONTROL -T crates/core/tests/fixtures/nrf52_rng/link.ld crates/core/tests/fixtures/nrf52_rng/main.c -o target/nrf52-rng-negative.elf
./.parity-build-guard.sh env NRF52_RNG_ELF="$PWD/target/nrf52-rng-positive.elf" cargo test -p labwired-core --test nrf52_rng_firmware -- --include-ignored --nocapture
./.parity-build-guard.sh env NRF52_RNG_ELF="$PWD/target/nrf52-rng-negative.elf" cargo test -p labwired-core --test nrf52_rng_firmware rng_firmware_overwrites_latched_value -- --ignored --nocapture
```

The final command is intentionally expected to fail with firmware result `0xbad00003`. The ELF writes `0x600dcafe` for success at RAM address `0x2003ff00`; a timeout or any other result fails the harness. The non-firmware tests compare stepped and batched peripheral time and exercise the VALRDY-to-STOP shortcut.

To exercise the scheduler-enabled core and the pre-existing secure-boot compatibility path:

```sh
./.parity-build-guard.sh env NRF52_RNG_ELF="$PWD/target/nrf52-rng-positive.elf" cargo test -p labwired-core --features event-scheduler,jit-framework,flex-script --test nrf52_rng_firmware -- --include-ignored --nocapture
./.parity-build-guard.sh env NRF52_RNG_ELF="$PWD/target/nrf52-rng-negative.elf" cargo test -p labwired-core --features event-scheduler,jit-framework,flex-script --test nrf52_rng_firmware rng_firmware_overwrites_latched_value -- --ignored --nocapture
./.parity-build-guard.sh cargo build -p firmware-nrf52840-secure-boot --target thumbv7em-none-eabi --release
./.parity-build-guard.sh cargo test -p labwired-wasm --lib playground_secure_boot_repro -- --nocapture --test-threads=1
```

In the original worktree, the positive firmware was first run before the fix with the same test and `--ignored --nocapture`; it failed with `0xbad00003`. After the fix the positive firmware returned `0x600dcafe` and all three fixture tests passed in both default and scheduler-enabled configurations. Both negative runs failed as intended with `0xbad00003` and Cargo exit 101. The two existing secure-boot playground tests passed. This measures one specified overwrite behavior (0/1 before, 1/1 after), not chip-wide parity; it does not compare timing, entropy, or run Renode or physical hardware.
