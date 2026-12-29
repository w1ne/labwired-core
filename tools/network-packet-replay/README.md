# Packet delivery and recovery replay

This runnable experiment uses the production `Ieee802154AirBus`, MAC frame filter,
FCS, hardware ACK generator and `EventScheduler`. It registers 60,000 sensor
endpoints and 25 router endpoints and advances 10 hours of virtual time. No
packet delivery result is taken from the queue benchmark.

## Run

Build the repository's Rust dependencies with its pinned toolchain first, or set
`REPLAY_DEPS_DIR` to an existing compatible Cargo `debug/deps` directory that
contains `serde` and `serde_json` rlibs. The default is `target/debug/deps`.
The script imports the actual production source files by path and extracts the
unchanged `FastHasher` from `crates/core/src/lib.rs`. It does not copy or replace
the medium or scheduler implementation.

The driver is split by concern: `replay.rs` (entry point and arguments),
`scenario.rs` (fixed schedule and RF file), `medium.rs` (media, registration and
blackout extent), `engine.rs` (event loop and MAC handlers), `wire.rs` (frame
bytes, event tokens, checksums), `outcome.rs` (counters, oracle, JSON report)
and `selftest.rs`. `driver_sha256` hashes all `*.rs` driver modules,
concatenated in sorted file-name order.

```bash
# Use an existing compatible dependency directory if CARGO_TARGET_DIR differs.
REPLAY_DEPS_DIR=/path/to/target/debug/deps tools/network-packet-replay/run.sh --build-only

tools/network-packet-replay/.build/packet-replay --self-test
tools/network-packet-replay/.build/packet-replay --scenario healthy > healthy.json
tools/network-packet-replay/.build/packet-replay --scenario blackout > blackout.json
tools/network-packet-replay/.build/packet-replay --scenario retry > retry.json
```

Only those three scenario names are accepted. Each scenario also accepts an
optional RF configuration (see "Opt-in RF medium" below):

```bash
tools/network-packet-replay/.build/packet-replay --scenario healthy \
  --rf-config tools/network-packet-replay/rf-illustrative-grid.json > rf.json
```

Without `--rf-config` the replay is unchanged. Each invocation writes one JSON
result to stdout. Invariant failures exit unsuccessfully. The generated
`.build/provenance.json` records the binary SHA-256, source SHA-256 values,
compiler and base Git revision. The source hashes identify the compiled source
when the worktree contains changes beyond that revision. `wall_s` measures
initialization plus replay, before JSON serialization; `peak_rss_kib` reads Linux
`VmHWM` at the end of replay. A `/usr/bin/time` wrapper can also measure the whole
process.

## Scenario and limits

The model is deliberately explicit:

- 25 **independent, isolated radio cells**, each with one router and 2,400
  registered sensors. There is no cross-cell propagation or interference
  unless `--rf-config` selects the shared RF medium.
- By default each sensor produces one sample every 300 seconds, for 120 reporting rounds.
  This offers 7,200,000 unique samples during `[0, 36,000 s)`.
- Each cell uses channel key 11. Primary slots are 125 ms apart. A complete
  exchange occupies 2 ms including a 16 us ACK timeout guard. Sensors sleep
  outside their own transaction; routers listen continuously.
- Every 39-byte MPDU contains extended source/destination addresses, a full
  64-bit sample identifier, generation time and FCS. The 8-bit MAC sequence
  number is not used as the unique sample identity.
- The blackout covers `[7,200 s, 10,800 s)` in cells 0 through 4. A data frame
  overlapping that window is suppressed by the medium and does not create an
  ACK. Other cells continue operating.
- The retry scenario permits one deferred retry after a matching ACK is absent
  at timeout. Its start is 3,600.0625 s after the original start. The extra half
  slot keeps replay traffic between primary slots. This is a fixed synthetic
  policy chosen to expose a recovery-versus-latency tradeoff. It is not a
  recommended production retry interval or a CSMA/backoff implementation.
- The router deduplicates full sample identities. A separate small experiment
  drops only an ACK: the sender retries, the router observes a duplicate, and
  the unique-delivery count stays at one.

The medium is ideal outside the declared blackout. Transmission slots exclude
collisions by construction. The scenario does not run production IoT firmware,
router routing protocols, congestion at upstream services, realistic path loss,
clock drift, battery models, or dynamic capture/collision physics. It is not a
claim that 60,000 native CPU instances or a real deployment have been validated.
The existing native CC2538 experiment is separate evidence.

The opt-in `with_listening_snapshot()` mode uses the listening/channel state
published before each transmission. It captures the generated ACK audience at
data-push time too; receiver state stays stable throughout each exchange here.
The constructor is intended for monotonically advancing behavioral workloads.
The default medium constructor retains native integration behavior. Sparse
pending audiences avoid scanning all sleeping sensors for every packet without
removing registered endpoints or silently discarding unobserved evidence.

## Results measured on Work-1, 2026-12-02

These are one measurement per scenario on a shared host, plus one deterministic
retry replay from an earlier revision. They have not been remeasured after the
replay watermark and air-retention changes and are not evidence of current
performance. They are not a performance comparison with another simulator.

| Scenario | Unique delivered | Data attempts | Interference drops | Recovered samples | Replay wall time | Peak RSS |
|---|---:|---:|---:|---:|---:|---:|
| Healthy | 7,200,000 | 7,200,000 | 0 | 0 | 9.2059 s | 17,676 KiB |
| Blackout; no retry | 7,056,000 | 7,200,000 | 144,000 | 0 | 11.9092 s | 17,592 KiB |
| Blackout; one deferred retry | 7,200,000 | 7,344,000 | 144,000 | 144,000 | 10.6796 s | 27,244 KiB |

All three runs had zero duplicate deliveries and zero pending-buffer evictions.
Matching ACK counts equaled unique deliveries. The retry adds 2% data attempts
and restores the 2% of offered samples lost during the blackout. This counts
packets, not energy consumption.

**Recovery has a latency cost.** Normal router delivery takes 1.440 ms, from
first transmission bit to the end of the data MPDU. Sender ACK completion takes
1.984 ms and the retry decision occurs at 2 ms. Recovered samples reach the
router after **3,600.06394 s**, approximately one hour. The mean generation-to-
delivery latency across all samples in the retry run is **72.00269 s**. Mean
latency in the no-retry case covers delivered samples only; its 144,000 missing
samples have no finite delivery latency.

The retry replay produced exactly the same JSON protocol results, including
all 60 timeline bins, all 25 cell reports and replay digest `367e2a840f855965`.
Only host wall time and RSS differed (9.9311 s and 27,356 KiB in the repeat).
The FNV replay digest is an event-order checksum; cryptographic artifact
identity is provided separately by SHA-256 in the manifest.

## Opt-in RF medium

`--rf-config FILE` replaces the 25 isolated ideal media with **one shared**
production `Ieee802154AirBus` in link-budget mode (ported from commit
`c2e10bf21c`, "opt-in calibrated IEEE 802.15.4 link budget and capture"). The
file supplies every RF value; the replay has no built-in calibration and
rejects a file without a `provenance` statement.

| Field | Meaning |
|---|---|
| `provenance` | Required source statement for every value in the file |
| `capture_margin_db` | A frame decodes only if it exceeds, by this margin, the peak linear sum of same-channel energy that is on the air at the same instant during the frame at the receiver. Interferers that never overlap each other are not summed |
| `sensor_radio`, `router_radio` | `tx_power_dbm`, `sensitivity_dbm`, `cca_threshold_dbm` |
| `cell_channels` | IEEE 802.15.4 channel 11..26 per cell; channels are orthogonal (no adjacent-channel leakage) |
| `intra_cell_loss_db` | Sensor to own router and back |
| `sensor_to_sensor_loss_db` | Inside one cell; `null` = sensors cannot hear each other |
| `inter_cell_loss_db` | 25x25 matrix, any radio of cell A to any radio of cell B; `null` = no coupling; diagonal must be `null` |
| `csma` | `{min_be, max_be, max_backoffs}` unslotted CSMA-CA (IEEE 802.15.4-2006 §7.5.1.4); `null` = transmit at the slot |
| `seed` | Deterministic SplitMix64 backoff draws |

Path loss is declared per radio group (sensor group and router group of each
cell), so the 60,085-radio fleet needs no pair table. With CSMA-CA, each data
frame waits `random(0..2^BE-1)` unit backoff periods (320 us), performs an
8-symbol CCA (128 us) evaluated when the window has ended, and starts 192 us
(aTurnaroundTime) after an idle CCA. A busy CCA increments NB and BE. After
`max_backoffs` busy CCAs the attempt is a channel-access failure; the existing
deferred-retry policy then applies. The cross-cell coupling, the capture
decision and the ACK withdrawal for collided data come from the medium.
Sensors that go to sleep release frames still on the air
(`abandon_unfinished`), so a shared medium does not retain them.

CCA sums the energy of the frames on the air at the same instant and compares
the peak in the 8-symbol window with the radio's `cca_threshold_dbm`.

The declared blackout is a window on a channel of the medium. On the shared
medium it therefore covers every cell on the channel of a declared cell. The
RF report states `declared_cells`, the cells it actually reached
(`affected_cells`, `affected_cell_ids`) and its `channels`; the run fails if
a cell outside that list records an interference drop. Each drop is attributed
to the transmitting sensor or router's cell and to the timeline bin containing
the frame's start, even when another cell's query resolves an ACK.

Limits of the RF mode: packet-level aggregate-power capture, not O-QPSK chip
decoding; no fading,
clock drift, adjacent-channel rejection, MAC frame retries
(macMaxFrameRetries) or slotted (beacon) CSMA-CA. Cell slots stay
synchronized across cells as in the ideal scenario, which is a worst case
for cross-cell overlap. RF outcomes have no closed-form oracle; the
conservation invariants and zero-eviction check still apply. A run with
any air fidelity warning (pending evictions, late publications or receive
history evictions) is rejected; RF reports show the last two as
`medium_late_publications` and `medium_history_evictions`, always 0.

`rf-illustrative-grid.json` is **not a calibration**. Its radio values cite
TI CC2538 typicals (SWRS096D sensitivity -97 dBm; CCA threshold -81 dBm from
the `CCACTRL0.CCA_THR` reset value and the SWRU319C 73 dB RSSI offset). Its
5x5 grid path losses, its 6 dB capture margin and the single shared channel 11
are placeholders. No board or site RF measurements were supplied. Results
show the mechanism and the cost at 60,000 sensors. They do not predict a
deployment. Replace the illustrative values with bench or site measurements
before drawing deployment conclusions.

### RF results with the illustrative grid, Work-1, 2026-12-07

One run per row on a shared host while other builds were running; wall time
is indicative only. All rows: 7,200,000 generated samples, zero pending
evictions, zero scheduler clamps, every invariant passed.

| Scenario | CSMA-CA | Unique delivered | Data attempts | Matching ACKs | Busy CCA | Wall time | Peak RSS |
|---|---|---:|---:|---:|---:|---:|---:|
| Healthy | none | 1,152,000 | 7,200,000 | 1,152,000 | n/a | 125.1 s | 18,572 KiB |
| Healthy | 3/5/4 | 1,799,821 | 7,200,000 | 1,261,081 | 0 | 214.8 s | 18,716 KiB |
| Retry (blackout + one deferred retry) | 3/5/4 | 3,195,541 | 12,670,710 | 2,595,013 | 0 | 279.0 s | 77,488 KiB |

Analysis:

- Without CSMA-CA, every cell transmits at the same slot instant. Only the 4
  corner routers keep a 6.2 dB signal-to-interference ratio (two -90 dBm edge
  neighbours and one -95 dBm diagonal neighbour against -80 dBm), which meets the
  6 dB margin: 4 cells x 2,400 sensors x 120 rounds = 1,152,000, exactly the
  measured value. This is an independent closed-form check of the capture rule.
- CSMA-CA backoff spreads the starts and raises delivery to 25.0 %. CCA never
  reports busy: neighbour cells arrive at -90 dBm or below, under the -81 dBm
  threshold, so they are hidden terminals. 538,740 delivered samples lost
  their ACK at the sensor.
- In the retry run all cells share channel 11, so the declared blackout of
  cells 0-4 silences the whole channel (1,313,894 interference drops).
  594,089 lost samples could not retry inside the 10 h horizon; 253,485
  deliveries were duplicates after ACK-only loss.
- Replay digests: `aec12b1ac11ff4d9`, `5e189e27c07c33c7`, `066aa7e9c6b1ea6a`.
  The ideal retry run still reproduces `367e2a840f855965` after this change.

## Verification

The fixed full-scale scenarios are checked against an independent arithmetic
oracle: 5 affected cells × 2,400 sensors × 12 lost rounds = 144,000 samples.
The retry oracle checks that exactly those samples produce one extra attempt
and are recovered, with the expected total latency. Per-sample bitsets verify
unique counts; the run rejects overlapping exchanges, events beyond the
horizon, scheduler time clamps, missing registrations and buffer evictions.

The self-test covers healthy delivery, data loss/recovery, ACK-only loss with
router deduplication, deterministic replay, and sustained exchanges beyond
the air buffer capacity on ideal and shared RF media. Medium tests cover sparse
membership, late wake and registration, exactly-once delivery to multiple
listeners, carrier retention, explicit eviction accounting, broadcast ACK
suppression and oversized MPDU rejection. The source module test suite passed
17 tests after these changes.

The RF self-test (two cells, four sensors, two rounds) adds six checks:
link budget without coupling equals ideal air, including the replay digest
(negative control); equal-power cross-cell overlap without CSMA-CA delivers
0 of 8; orthogonal channels and interference 20 dB below the wanted signal
deliver 8 of 8 (negative controls); CSMA-CA with audible neighbours delivers
6 of 8 with 3 busy CCAs and replays identically; hidden terminals deliver
1 of 8 with no busy CCA; invalid or unexplained configurations are rejected.
Medium tests add sensitivity and CCA thresholds, equal-power collision with
ACK withdrawal, receiver-specific capture, group path loss across cells,
pair-over-group precedence, CCA window edges, CSMA-CA backoff exponents,
sleeping-receiver release and retention of interfering energy for a late
receiver. With the earlier floor rule, that last test fails.

### Delivery metrics

`events_processed` counts scheduler events drained during the run, including
retry work. `sensors_by_unique_deliveries` maps each delivery count to the
number of sensors with that count. It includes sensors with zero deliveries.
For example, `{"108":12000,"120":48000}` means 12,000 sensors missed 12 of
120 reports and the other 48,000 delivered every report.

The p50, p95 and p99 latency fields use nearest rank over the first successful
delivery of each sample, measured from its original creation time. A retry
includes the wait. Duplicate deliveries do not count. An empty distribution
returns null. Memory use scales with sensor count and distinct latency values.

Use `--sensors N` to change the population for any scenario. The default is
60,000. Each of the 25 routers serves the same number of sensors, so N must
be a positive multiple of 25 up to 60,000. The retry offset remains half a
slot after the one-hour delay. For example, run
`.build/packet-replay --scenario retry --sensors 100` for four sensors per router.

Use `--period-s 60 --sensors 1000` for one sample per minute from each of
1,000 sensors. The interval must divide 3,600 seconds evenly so outages
cover whole rounds. The 13-bit round index limits a 10-hour run to intervals
of at least 5 whole seconds. The driver also checks that a half-slot can
contain the exchange, including the configured worst-case CSMA-CA backoff.

### Reporting clock drift

In the RF JSON, set `cell_clock_ppm` to an array of signed 16-bit integers,
one per router. A positive offset means a faster clock. Each cell starts at
time zero and schedules all its sensors against that clock. The simulator
converts each local deadline to global nanoseconds by dividing by
`1 + ppm / 1000000` and rounding down. Air time, backoff, blackout windows
and retry delays stay on the global clock. Omitting the array keeps the
original schedule. A run is rejected if the maximum accumulated skew plus
the worst-case exchange consumes a half-slot. This preserves the report
count and reserved retry windows. The offset is constant throughout the run.

### Synchronized reporting bursts

Set `burst_size` in the RF JSON to group consecutive sensors within each
cell. Each group releases its reports at the first member's scheduled time.
For example, 100 sensors across 25 cells and `"burst_size": 4` release
all 100 reports together when cell clocks agree. A final partial group
keeps its first slot. Omit the field or use 1 for the original schedule.
The maximum is the sensor count per cell. Reporting cadence and offered
load stay constant. Channel access can still spread actual transmissions.

The shared RF replay budgets a data frame and an ACK per simultaneous
sender across cells, with a minimum depth of 256 and a maximum of 2,048.
These are retention limits, not delivery guarantees. The driver rejects
runs with pending evictions. Native radio queues keep their existing limits.

### Router receive outage

Add `"router_outage": {"cell": 0, "start_ns": 3600000000000, "end_ns": 7200000000000}`
to the RF JSON to disable router 0 reception and automatic ACKs during
the second hour. The interval includes its start and excludes its end.
Sensors keep transmitting. Other routers sharing the channel keep listening.
The original receive filter resumes at the end. This models radio availability
only. It does not simulate reboot, association or backlog recovery.

### Temporary link loss

Use `"link_window": {"sensor": 0, "start_ns": 3600000000000, "end_ns": 7200000000000, "loss_db": 120}`
to model one sensor moving behind an obstruction during the second hour.
This replaces the loss in both directions on its own router link. Each
frame, including an ACK, samples loss at its first bit in the half-open
interval. The previous loss applies again at the end. The caller supplies
the loss. Position, handover and effects on other links are outside this model.
