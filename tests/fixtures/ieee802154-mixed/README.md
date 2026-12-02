# Mixed native/behavioral radio witness

Original CC2538 bare-metal guest (no customer firmware), built with arm-none-eabi-gcc using build.sh. The guest boots from its CCA, configures its actual modeled RF peripheral, receives a ping from a behavioral endpoint, checks payload and FCS status, leaves the model's automatic ACK interval clear, transmits pong, and writes an SRAM mailbox. The host checks both memory and the actual air trace. Run `cargo test -p labwired-core --features event-scheduler --test ieee802154_mixed_world`.

Negative cases: wrong channel/address produce no native reception, corrupt FCS reaches the receive FIFO with CRC_OK clear but firmware refuses to answer. No physical RF or collision fidelity is implied.

For live native reference execution through the same generic World:

```sh
cargo run -p labwired-core --features event-scheduler --example ieee802154_mixed_reference -- "$PWD" "$PWD/tests/fixtures/ieee802154-mixed/cc2538-mixed.elf"
```

The example emits JSON lines with the actual SRAM mailbox, native cycles, endpoint identities and captured MPDUs. It executes five cases: valid exchange, wrong channel, wrong address, bad CRC and controlled blackout recovery. The private network-page adapter independently checks exact packet bytes, timing and native memory. It does not replay a saved trace.

## Connectivity fault / recovery witness

The existing IEEE 802.15.4 medium can now accept a fixed, channel-specific
interference schedule before the first transmission. A half-open blackout drops
every overlapping MPDU, including ACKs; a blocked data frame produces no
automatic ACK. The frame remains visible to carrier sensing and the trace flags
it. Model-induced drops and pending-buffer evictions are independent counters.
This is deterministic fault injection, not RF propagation or collision modeling.

Run the exact MAC-level comparison and the native World integration test:

```sh
cargo test -p labwired-core --lib ten_hour_connectivity_replay_quantifies_retry_tradeoff -- --nocapture
cargo test -p labwired-core --test ieee802154_mixed_world -- --nocapture
```

The MAC-level test drives the existing medium for 10 virtual hours across 25
independent synthetic cells (100 sensors, 25 routers, 300 s sample period). Five
cells experience a one-hour blackout. The no-retry policy loses 240 of 12,000
samples; a single fixed 3,601 s retry recovers those samples with 240 additional
attempts. It checks actual MPDU bytes, ACK sequence, deterministic replay and
zero simulator buffer evictions. This is a behavioral test driver, not the
CowManager protocol or a 60,000-node packet-level benchmark. The native test
independently checks the CC2538 fixture mailbox before and after the blackout.

## Fleet comparison

The full 60,000-sensor, 25-router, 10-hour packet comparison is in
[`tools/network-packet-replay`](../../../tools/network-packet-replay/README.md).
It uses the same production medium and scheduler with explicit sleeping sensor
listeners, independent cells and a fixed transmission schedule. Its sender retries
only after a matching ACK is absent; the router deduplicates application samples.
The fleet is behavioral. This native ELF remains the separate target-execution
witness. These fixtures do not qualify customer firmware, overlapping native
TX/RX timing, path loss, cross-cell interference or dynamic collisions.
