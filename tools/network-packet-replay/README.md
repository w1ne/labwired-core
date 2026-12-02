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

```bash
# Use an existing compatible dependency directory if CARGO_TARGET_DIR differs.
REPLAY_DEPS_DIR=/path/to/target/debug/deps tools/network-packet-replay/run.sh --build-only

tools/network-packet-replay/.build/packet-replay --self-test
tools/network-packet-replay/.build/packet-replay --scenario healthy > healthy.json
tools/network-packet-replay/.build/packet-replay --scenario blackout > blackout.json
tools/network-packet-replay/.build/packet-replay --scenario retry > retry.json
```

Only those three scenario names are accepted. Each invocation writes one JSON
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
  registered sensors. There is no cross-cell propagation or interference.
- Each sensor produces one sample every 300 seconds, for 120 reporting rounds.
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
collisions by construction. The scenario does not run CowManager firmware,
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
retry replay. They are not a performance comparison with another simulator.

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

## Verification

The fixed full-scale scenarios are checked against an independent arithmetic
oracle: 5 affected cells × 2,400 sensors × 12 lost rounds = 144,000 samples.
The retry oracle checks that exactly those samples produce one extra attempt
and are recovered, with the expected total latency. Per-sample bitsets verify
unique counts; the run rejects overlapping exchanges, events beyond the
horizon, scheduler time clamps, missing registrations and buffer evictions.

The self-test covers healthy delivery, data loss/recovery, ACK-only loss with
router deduplication, and deterministic replay. Medium tests cover sparse
membership, late wake and registration, exactly-once delivery to multiple
listeners, carrier retention, explicit eviction accounting, broadcast ACK
suppression and oversized MPDU rejection. The source module test suite passed
17 tests after these changes.
