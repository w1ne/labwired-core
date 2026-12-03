# MSP430F2619 current-main refresh (2026-12-03)

The standing brief named MSP430 as the hard case: zero counted parts because
`crates/core/src/cpu/msp430.rs` did not exist. The CPU core is now present and
the imported scoreboard counts five MSP430 targets. This note records a fresh
measurement of the exact imported `msp430f2619` system on current `main`; it is
not a new platform.

## Command

```
CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0 \
  /usr/bin/python3 scripts/run_renode_onboarding_inventory.py --only msp430f2619
```

Only that target ran. The other 230 committed measurements were preserved.

## Result

- Status `pass`; ELF entry `0x2218`; 400,000 steps executed, 399,999
  instructions, 400,038 device cycles; stop reason `max_steps`.
- `PASS 3/3 checks`:
  1. `uart_ordered` over four lines: boot banner, `checks ... DONE rx=52`,
     `PUC WDTIFG=1`, and the smoke-complete line;
  2. `uart_contains "MSP430F2619 UART1 ok"`;
  3. `expected_stop_reason max_steps`.
- JUnit: 4 test cases (run plus the three assertions), 0 failures, 0 errors.

## Cold-build caveat

The lane target directory had been recreated, so the CLI build was cold and
sccache reported its server down. `build_cli` took 522.423 s; the smoke itself
took 0.428 s. The scoreboard elapsed row (522.901 s) is therefore dominated by
the host build and is not comparable with the warm/shared-CLI rows. It stays
under the 3600 s threshold. The `sccache` warning at the top of `run_smoke.log`
is cargo output captured by the runner, not a smoke-stage message.

## Limits

Repository CLI simulation evidence for the imported profile. It is not hardware
confirmation and not a hosted `labwired_verify` verdict. The smoke asserts the
UART and reset path only; it does not claim every MSP430F2619 peripheral.
