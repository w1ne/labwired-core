# nRF5340 CACHE window omission control — 2026-11-29

## Failure identity

- Repository revision: `ff62b287426694750a3243a409aa59e993f16fbd` (`origin/main` at round start).
- Board/system: `nrf5340dk`; chip profile: secure `nrf5340dk/nrf5340/cpuapp`.
- Firmware: committed unmodified Zephyr v3.7 `tests/fixtures/nrf5340-zephyr-hello.elf`, SHA-256 `ced7fe89f6b718c86c1d91b03d9bc1585954c6375c2d01de010e67b3f4484b7f`.
- Restored chip YAML SHA-256: `fd505e156910f39fff550a2a8a3855cfd1e7ce5390d0c314d2541034629a962f`.
- Omission-control chip YAML SHA-256: `2d285519a51e6148921e143d13dd73674ab1fc294caa70d4d0a9323984da6811` (the only change was removing the CACHE window).
- Oracle: `firmware_survival::test_nrf5340_zephyr_survival`; valid PC range plus UART must contain `Hello World! nrf5340dk/nrf5340/cpuapp`.
- Runs used `LABWIRED_TRACE_VIOLATIONS=1 CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0 cargo test -p labwired-core --test gates test_nrf5340_zephyr_survival -- --nocapture`.

## Timeline and observations

The restored profile passed 1/1 in 0.65 s. With only the CACHE window removed, the run emitted `BUS_VIOLATION write_u8 addr=0x50001500 val=0x01`, then failed the UART oracle with empty output (0/1, 0.58 s). The captured logs are `restored-cache-survival.log` and `omitted-cache-survival.log`.

The vendored nRF5340 SVD identifies CACHE_S at `0x50001000` and ENABLE at offset `0x500`; the violated address is exactly CACHE_S.ENABLE. The test log has no simulator step counter or faulting PC, so temporal detail beyond the ordered violation and missing-banner assertion is unavailable.

## Ranked causal chains

### Candidate C1 — the firmware needs the CACHE address window mapped

- Link 1: omitting the window causes the ENABLE store to become a bus violation. **For:** the omission log reports the store at `0x50001500`; the SVD maps ENABLE at that exact offset. **Against:** none collected.
- Link 2: the violation precedes failure to print the expected banner. **For:** the same run reports empty UART output and fails the survival assertion. **Against:** no instruction-level trace was collected.
- Weak link: the test does not expose the exact faulting PC or subsequent exception path.
- Confirm: restore the original zero stub and replay the same ELF and UART oracle; pass confirms the mapped window is sufficient for this boot path.
- Kill: if the restored profile still fails with the same identity and oracle, the missing-window chain is insufficient.

### Candidate C2 — cache-enable semantics are required for this banner boot

- Link 1: firmware writes ENABLE=1, so the cache must become functionally enabled for boot. **For:** the SVD defines the ENABLE bit and the firmware writes it. **Against:** the restored zero stub drops writes and the same firmware still passes.
- Link 2: absent cache effects prevent UART output. **For:** none collected. **Against:** the zero-stub control emits the banner.
- Weak link: no test observes memory/cache behavior, only the startup banner.
- Confirm: a cache behavior model changes the result of a cache-specific oracle compared with the zero stub.
- Kill: a cache-specific oracle remains identical with the zero stub and a behavior model.

### Candidate C3 — unrelated firmware or simulator instability

- Link 1: a transient failure prevents boot. **For:** none collected. **Against:** the same fixture passes with the original profile and the only profile change is CACHE-window removal.
- Weak link: a single pass/fail pair does not characterize nondeterministic behavior.
- Confirm: repeated restored-profile runs fail under the same inputs.
- Kill: repeated restored-profile runs pass while the omitted-window control reproduces the same violation.

Cheapest discriminating test: restore the CACHE zero-stub window and replay the same survival test; separates C1 from C3; expected outcomes are banner pass for C1 and a repeated unrelated failure for C3.

## Test results and disposition

- Restored-profile control: **PASS**, 1/1. The zero stub's address window is sufficient for this survival path.
- Omission control: **FAIL**, 0/1. The address window cannot be removed without breaking this firmware path.
- No peripheral behavior was made real. The CACHE placeholder stays mapped and remains explicitly classified as an unmodeled zero stub. The experiment does not prove the cache enabled, affects memory reads, counts hits/misses, or implements invalidate/erase.
- Regression control: the original survival oracle was rerun after restoring the exact original profile hash and passed.
- Remaining gaps: CACHE register semantics and data-path effects, profiling counters, invalidate/erase behavior, and silicon comparison remain unverified. No physical board evidence was collected.
- Inventory scoreboard is unchanged: **245 descriptors; 231 booted; 231 booted and smoke-passing; 14 `not_run`; 0 failures among attempted runs**. nRF5340 is outside the imported 245, so no inventory or scoreboard aggregator was run.

Repository commit/push/PR actions are authorized by the standing lane brief; no hardware or customer action was taken.
