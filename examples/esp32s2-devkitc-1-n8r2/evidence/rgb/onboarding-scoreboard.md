# Onboarding Smoke Scoreboard

- targets_total: `1`
- run_attempted: `1`
- booted: `1/1`
- boot_and_smoke_passed: `1/1`
- not_run: `0`
- pass: `1`
- fail: `0`
- pass_loading_zero_answering_windows: `0/1`
- pass_observable_assertions: `1/1`
- pass_stop_reason_only: `0/1`
- pass_depth_unknown: `0/1`
- pass_claimed_peripherals_total: `3`
- pass_claimed_peripherals_median: `3`
- median_elapsed_ms: `122066`
- median_elapsed_seconds: `122.066`
- threshold_seconds: `3600`
- threshold_met: `1/1`

> `booted` means a real run produced a result with at least one executed firmware instruction. A smoke pass proves only the assertions in that target's script, not full peripheral coverage. `not_run` means no firmware run was attempted for that descriptor. `Zero Windows` lists the peripherals in the chip the target's system actually loads that are allowlisted stubs (`crates/core/src/bus/known_stubs.rs`) and answer reads with zeros; a pass with zero windows did not exercise those blocks. `Smoke Depth` is `stop_reason_only` when the script asserts nothing but `expected_stop_reason` (the CPU stepped to its budget without faulting; no UART, memory or GPIO result is checked) and `observable` when it also checks a UART, memory, GPIO or fidelity result. `Claimed` is the number of peripheral windows the loaded chip profile declares and `Checks` the assertion kinds the smoke script uses; a smoke rarely exercises every claimed window, so a large `Claimed` next to a single `uart_contains` is a profile claim the smoke does not prove.

| Target | Status | Run Attempted | Booted | Smoke Passed | Elapsed (ms) | Elapsed (s) | Threshold Met | Smoke Depth | Claimed | Checks | Zero Windows | Failure Stage | Hint | Signature |
|---|---|---|---|---|---:|---:|---|---|---:|---|---|---|---|---|
| `esp32s2-devkitc-1-n8r2-rgb` | `pass` | `True` | `yes` | `yes` | `122066` | `122.066` | `True` | `observable` | `3` | `uart_contains` | 0 | `n/a` | n/a | n/a |
