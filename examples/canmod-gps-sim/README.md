# canmod-gps-sim — simulated CSS Electronics CANmod.gps

A GNSS/IMU-to-CAN module modelled in LabWired. The firmware synthesizes a
deterministic GNSS track and broadcasts CSS Electronics' real **canmod-gps.dbc**
message set (9 messages, classical CAN IDs 0x1–0x9) on the STM32F103 bxCAN
peripheral in internal loopback.

**MCU note:** the STM32F103 is a *compute stand-in* — CANmod.gps's real MCU is
undisclosed. The CAN frames on the wire are bit-accurate to the published DBC
regardless of the core that produces them.

## Run
```
cd firmware && make
cd .. && cargo run -q -p labwired-cli -- test --script canmod-smoke.yaml \
  --output-dir out --no-uart-stdout
```
`out/uart.log` shows decoded GNSS values and raw frames in hex. Firmware
checks the loopback ID, length and bytes before printing each `CAN_TX` line.
A missing or mismatched echo stops the run with `CAN_LOOPBACK_FAILED` and
prevents the final success marker.

## Fidelity gate
`canmod-gps.dbc` is CSS Electronics' own published database (from their
[api-examples](https://github.com/CSS-Electronics/api-examples) repository).
`decode_check.py` feeds the sim's on-wire frames back through **cantools** — the
same decoder a real CANmod.gps user runs — and asserts every signal resolves to
the intended physical value against that DBC:
```
python3 decode_check.py out/uart.log
```
CI runs this on every push, so "bit-accurate to the published DBC" is proven by a
scorer, not asserted. (CSS Electronics is credited as the DBC's author; this
example implies no affiliation.)

## Determinism
Two runs produce a byte-identical `uart.log` (the simulator is fully
deterministic). This is what makes the module usable as a reliable CI gate.

## Stream decoded CAN recordings

Install cantools in your Python environment (tested with 46.0.0). Run from
this directory after the smoke test.

```sh
python3 ../../tools/can_dbc.py canmod-gps.dbc --format uart out/uart.log
python3 ../../tools/can_dbc.py canmod-gps.dbc recording.jsonl
python3 -u ../../tools/can_dbc.py canmod-gps.dbc --format candump < capture.log
```

Omit the input path to read stdin. The default input is a LabWired CAN
recording (JSONL v1). The decoder preserves its header and wraps each frame
with its message name, physical signal values and units. Candump timestamps
remain in seconds. UART mode reads this fixture's standard-ID CAN_TX lines
without inventing timestamps. Unknown IDs, remote requests and invalid
payloads produce an error record and a nonzero exit status at EOF.

## Native replay and WebAssembly

Run the native CLI on a LabWired CAN bridge recording or a candump log.

```sh
labwired can-decode --dbc canmod-gps.dbc recording.jsonl
labwired can-decode --dbc canmod-gps.dbc --clock-hz 1000000 < capture.log
```

The CLI reads the entire recording, orders frames by cycle and emits one
JSON line per frame. Each row keeps the raw frame, controller, clock rate and
cycle. For candump, use one interface per file. The default clock is 1 GHz.
Epoch timestamps are relative to the first frame. JSONL keeps its own clock.
An unknown ID, remote request, payload length mismatch or unknown selector
produces an error row. Later frames still decode. The command exits with
failure if any row failed. An invalid recording or database stops the command.

For live data, create a WebAssembly `CanDbcDecoder` from DBC text once.
Call `decode(id, extended, bytes)` on each data frame with a Uint8Array.
Keep the source frame and time alongside the returned message, signals
and units. Catch exceptions per frame and call `free()` after the capture.

The native reader supports standard and extended IDs, signed and unsigned
integer signals, both byte orders, linear scaling and one unsigned multiplexor.
It returns numeric physical values. It rejects floating-point signal declarations,
extended multiplexing and raw integers that would lose precision on conversion
to a nonconstant JavaScript number. Keep using the cantools utility above for
other DBC features or the example's UART log.
