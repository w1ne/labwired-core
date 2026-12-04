# nRF5340 IPC window identity and boot boundary — 2026-11-29

This profile-boundary check covers the authored nRF5340 application-core
profile. `nrf5340` is outside the imported 245-platform Renode inventory. The
inventory scoreboard remains **245 descriptors; 231 booted; 231 boot-and-smoke
passed; 14 `not_run`; 0 failed attempted runs**.

## Evidence

- Repository revision before the profile change: `8804b5422343183dc9949cc5a5a9504fd8859b7e`.
- Firmware: committed, unmodified Zephyr v3.7 `nrf5340dk/nrf5340/cpuapp` hello-world ELF, SHA-256 `ced7fe89f6b718c86c1d91b03d9bc1585954c6375c2d01de010e67b3f4484b7f`.
- Original profile SHA-256: `3dfa37a9bb30708835514d13d3d95cb4a97b8395d4774056779f28eb424b77f6`.
- Omission-control profile SHA-256: `de0cd9cbc86a91ed5c5d2ec246e4670435e5c1bcb8f8a854ec855a62ad3027fd`; the only difference was removing the `trim_analog` page at `0x5002A000`.
- Renamed IPC profile SHA-256: `f3d03e9b60732ddba92de6ae84bd2d6b9334d7918e40f013d2107912615794e1`.
- Oracle: `firmware_survival::test_nrf5340_zephyr_survival`; it requires a valid PC range and the UART banner `Hello World! nrf5340dk/nrf5340/cpuapp`.
- Restored profile: **PASS**, 1/1; no `BUS_VIOLATION` line. See [`restored-profile.log`](restored-profile.log).
- Omission control: **FAIL**, 0/1; the log records `BUS_VIOLATION write_u8 addr=0x5002A5B8 val=0x00`, then an empty UART result. See [`omitted-window.log`](omitted-window.log).

The vendored nRF5340 SVD identifies the secure peripheral at `0x5002A000` as
`IPC_S`; offset `0x5B8` is `RECEIVE_CNF[10]`. Nordic's [IPC register map](https://docs.nordicsemi.com/r/bundle/ps_nrf5340/page/ipc.html)
and [application-core memory map](https://docs.nordicsemi.com/r/bundle/ps_nrf5340/page/chapters/memory/appmem.html)
confirm that identity and base address.

After the rename and debug-schema update, the same Zephyr gate passed **1/1**
with no bus violations; see [`renamed-profile.log`](renamed-profile.log).
The SVD profile gate passed **1/1**, and the known-stub registry checks passed
**3/3**; see [`svd-conformance.log`](svd-conformance.log) and
[`stub-registry.log`](stub-registry.log).
The committed logs have trailing whitespace and terminal blank lines trimmed;
the test output and results remain unchanged.

## Change and limit

The omission control shows that the Zephyr banner path needs the address page.
It does not prove that IPC semantics are needed or modeled. Renamed the window
from `trim_analog` to `ipc`, added the SVD debug schema, and registered the type
as `nrf5340_ipc_stub`. The implementation still drops writes and returns zero.
It does not model channel delivery, event/IRQ routing, GPMEM state, DPPI/PPI
connections, or communication with the network core. The FICR trim table remains
erased, and analog calibration remains outside the measured boot path.

No imported onboarding metric changed, so the inventory runner and scoreboard
aggregator were not run. The three inventory counts above are unchanged.
