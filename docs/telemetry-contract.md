# Instrument telemetry contract (`labwired.telemetry/v1`)

All execution providers send instrument data in one shape. Providers are the
Core machine (`labwired-core`), the hosted and browser Flex runtimes, and
Linux-on-Flex nodes. The logic analyzer, oscilloscope, serial monitor, pin
probes and the LED, display and actuator views all read this stream, so no
consumer needs code for a specific provider.

The types and comparison functions are in `crates/core/src/telemetry.rs`. That
module has no Flex dependency and contains no part data. The JSON for each
sample is the same as Flex `flex_abi::contract::PinSample` and the app's
`FlexTelemetrySample` (`packages/board-config/src/flex/telemetry.ts`).

## Frame

```json
{ "contract": "labwired.telemetry/v1",
  "timestamp_ns": 20833333,
  "dropped": 0,
  "initial": [{"timestamp_ns": 0, "part": "U1", "pin": "PA6", "level": false}],
  "samples": [{"timestamp_ns": 1234, "part": "U1", "pin": "PA6", "level": true},
              {"timestamp_ns": 100000, "part": "U1", "pin": "PB1", "voltage_v": 4.71}],
  "serial":  [{"timestamp_ns": 5555, "part": "U1", "port": "uart1", "direction": "tx", "byte": 70}] }
```

| Field | Meaning |
|---|---|
| `timestamp_ns` | Simulated time the provider had reached at the drain. Every event in the frame is at or before it. It is a JS-safe integer. |
| `part`, `pin` | Canonical `DeviceGraphV3` part ref and pin name, the same IDs used by System, schematic, PCB and firmware. `part` is empty only when the producer knows just a HAL pin number, and then `pin` is that number in decimal. |
| `level` | Digital pad level after the transition. One sample is one edge. |
| `voltage_v` | Analog pad voltage, in volts, at the end of the solver step. |
| `serial` | One byte on a part's port, stamped on the same clock as the pins. |
| `dropped` | Total observations lost to bounded buffers in this capture. |
| `initial` | Pin levels when the capture started. Only the first frame of a capture has them. |

## Semantics (the Core behaviour that a provider must reproduce)

1. **One clock.** Pins, analog samples, serial bytes and part state all use
   the simulated nanosecond. Core converts cycles with
   `floor(cycles * 1e9 / hz)` (`telemetry::cycles_to_ns`, the same as
   `world::cycles_to_ns`). Each provider stamps events with its own simulated
   time and never with host time.
2. **Exact digital timing and identity.** Edge times, `part`/`pin`, levels,
   the `initial` levels and the frame's end time `timestamp_ns` are compared
   exactly. There is no tolerance on time.
3. **Ordering.** Events within a frame are in non-decreasing time order. If
   events on different pins have the same nanosecond, their order is not
   observable, so comparison sorts them by (`part`, `pin`). This matches the
   order Core uses inside a cycle, which is by channel. Events on the same pin
   at the same nanosecond keep the producer's order. Core records at most one
   edge per channel per cycle, and the last write in the cycle wins.
4. **Batching invariance.** Joining the frames of a capture (`telemetry::concat`)
   gives the same trace for any drain cadence. No frame goes back in time.
   An event can carry the same timestamp as the previous drain's
   `timestamp_ns`, because Core stamps events at the end of a step with the
   step boundary.
5. **Bounded buffers fail loudly.** Overflow increments `dropped` and must never
   reorder events. A trace with `dropped > 0` cannot prove parity, so `compare`
   rejects it. Core's edge ring holds `LOGIC_RING_CAPACITY` edges. The UART
   bytes come from the bus-trace ring that all buses share, and
   `telemetry::bus_trace_lost` adds the bytes evicted from it to `dropped`. When a
   provider must keep a long run, it uses `LogicEdgeAccumulator`, which
   applies a separate limit to each channel.
6. **Capture lifecycle.** Installing a watch set (Core `logic_watch`) starts a
   capture. It returns the initial levels and restarts the edge cursor at 0.
   A firmware reset (`Machine::reset`) is not a new capture. The clock keeps
   running and the capture continues, so timestamps never go backwards when
   the firmware resets. Only a new run or a new watch set starts a new
   capture.
7. **PWM.** A PWM output is reported as its real edges. Frequency and duty
   are calculated from those edges over whole periods, the way a scope does
   it (see `tests/stm32/stm32f103_arduino_pwm.rs`). A provider that generates
   PWM lazily must put every edge on the exact nanosecond, calculated from the
   enable time. It must not add up rounded periods.
8. **Analog sampling.** Each sample is stamped at the end of the co-sim step
   that produced it (`AnalogSample::time_ns`). Only volt channels that belong
   to a pin become `voltage_v` samples. Current and rpm channels stay on the
   analog series.
9. **Serial.** Byte values, timestamps and order per (`part`, `port`,
   `direction`) are exact. Bytes from different streams at the same
   nanosecond are compared in identity order. Core stamps each byte with the bus cycle at which it was transferred
   (`BusTrace::uart_bytes_since`).
10. **LED, display and actuator sync.** An LED is a pin load, and its state
    comes from the pin samples and voltages in the same frame. A display
    framebuffer or an actuator pose is a snapshot taken at the drain, and its
    `simulated_us * 1000` must equal the frame's `timestamp_ns`. The app
    already enforces this for mechanical poses in `flexMechanicalSnapshot`.
    A snapshot includes the effect of every pin event at or before that time,
    and of no later event.

## Tolerances

Only physical quantities get a tolerance. Time, identity, levels and serial
bytes do not.

| Quantity | Tolerance | Why |
|---|---|---|
| `voltage_v` | `abs 1 mV + 0.1 % of reference` | Covers providers that store whole millivolts, Core's f32 trace storage, and solver step differences at the same timestamp. |
| PWM frequency and duty (derived) | Exact, because they come from exact edges. The Core tests check 1 kHz ± 1 Hz and duty ± 0.001 against the library's own arithmetic. | |

## Commands

```bash
# Core baseline: batch invariance, the golden trace, 7 negative controls, analog tolerance
cargo test -p labwired-core --test analog telemetry_contract

# Capture a reference trace for another provider to compare against
LABWIRED_TELEMETRY_OUT=/tmp/core-f103.json cargo test -p labwired-core --test analog telemetry_contract

# Refresh the committed golden after an intended Core timing change (review the diff)
LABWIRED_BLESS=1 cargo test -p labwired-core --test analog telemetry_contract
```

To compare another provider, run the same firmware, project its drain onto a
`TelemetryFrame` with the same `part`/`pin` IDs, and call
`telemetry::compare(&core_reference, &candidate, Tolerance::default())`.
Python, JS or a private crate can deserialize the reference JSON directly. The
golden file is `tests/fixtures/telemetry/stm32f103-pwm.core.json`.

### Cold and warm timing

- **Cold** covers process start, module compile or instantiate, and the first
  run. Report it separately and never add it to warm numbers.
- **Warm** covers repeated runs in the same process after one discarded run.
  Measure only the simulated run, with instruments enabled, and report the
  median and maximum of at least 5 runs.
- **The 500 ms simulation wall applies to each warm simulation run of a
  standard verification sweep.** The Flex enforcement is in
  `labwired-flex/proofs/run_proofs.sh` and
  `crates/flex-runtime/tests/e2e_proofs.rs`. Do not turn off instruments or
  shrink the capture to meet the wall.
- Core reference timing comes from
  `cargo test -p labwired-core --test analog telemetry_contract -- --nocapture`
  wall time after a warm build. The suite runs 1.5 M simulated STM32
  cycles (20.8 ms simulated) twice, plus 5 ms of AVR/analog.

## Integration

**Hosted Flex (`flex-runtime`, private).** `PinTelemetry.samples` already uses
the `PinSample` JSON. Make each drain a `TelemetryFrame`:

- add `contract`;
- move `terminal_window.initial` to `initial` on the first frame of a capture;
- add timestamped `serial` events in place of the untimed `uart_tx` string
  map.

Keep the packs and the runtime private. Core supplies only this contract and
the reference trace. A private test can deserialize
`tests/fixtures/telemetry/*.core.json`, or take a fresh trace from
`LABWIRED_TELEMETRY_OUT`, and then apply the same rules. A Rust test can call
`labwired_core::telemetry::compare`.

**Browser `flex-wasm` and Core WASM.** Core WASM currently exports
`read_logic_edges` (in cycles), `engineClockHz`, `analog_trace_snapshot` (in ns)
and the UART drains separately. Add one export that builds a `TelemetryFrame`
from these with `samples_from_logic`, `samples_from_analog` and
`serial_from_bus_trace`. The caller passes the watch-set `PinId`s, so the
browser no longer converts cycles to ns. `flex-wasm` returns the same frame.
Send it as one bounded batch per animation frame. Never poll edges one at a
time.

**Application (`w1ne/labwired`).** Validate each frame with the existing
`parseFlexTelemetry` rules, which are the same as `telemetry::validate`. Feed
`LogicAnalyzerPanel`, `OscilloscopePanel`, the serial monitor, the probes and
the part views from that one parsed frame for every provider. When the
contract source is used, remove the cycle-to-ns conversion in
`scopeDataSource.engineClockHz`. Do not add Flex-only panels.

## Gaps still open in the providers (as of this contract)

| Gap | Provider | Effect |
|---|---|---|
| Serial has no timestamps (`uart_tx: BTreeMap<i32,String>`) | hosted Flex | The serial monitor cannot be aligned with pins. Point 9 fails. |
| Voltages are stored as whole millivolts (`Value::Millivolts`) | hosted Flex | 0.5 mV quantization. This is inside the 1 mV tolerance. |
| The 4096/8192-sample terminal window evicts the oldest samples | hosted Flex | Long runs get `dropped > 0` and cannot prove parity. Drain periodically or keep a per-channel accumulator (Core `LogicEdgeAccumulator`). |
| A PWM edge and a direct write on the same pin at the same ns are both emitted (periodic first) | hosted Flex | Core keeps one edge per channel per cycle (the last write wins). Flex must collapse these to the final level. |
| There is no instruction timing (the firmware is portable, with no CPU) | all Flex | Clock-defined signals (timer PWM, scheduled delays, bus clocks) must match exactly. The absolute phase of edges timed by firmware instructions (for example a `digitalWrite` in `setup()`) cannot match Core. Conformance traces for Flex therefore use clock-defined stimuli. |
| No frame export exists yet. Instruments get cycles plus `engineClockHz` | Core WASM | The browser converts the time base itself. Add the single frame export described above. |
| The contract carries only Boolean levels, not four-state drive (z/x from `logic_read_states`) | contract v1 | High-Z and contention are shown only by the Core-specific state reader. A planned v2 field will carry them. |
| Decoded I2C/SPI transactions are not in the frame | contract v1 | Decoders work on the pin edges, which carry the same data. Core's bus-trace payloads stay a Core-only cross-check. |
