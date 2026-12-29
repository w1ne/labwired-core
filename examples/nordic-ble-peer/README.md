# Nordic and ESP32-C3 advertising replay

Build from the repository root with Arm GNU GCC, PlatformIO, wasm-pack and Node 22.

```sh
bash scripts/ci/fetch-c3-ble-flash.sh fixtures/esp32c3-ble scripts/ci/c3-ble-node-flash.sha256
make -C examples/nordic-ble-peer
wasm-pack build crates/wasm --release --no-opt --target nodejs --out-dir "$PWD/target/wasm-node" -- --locked
node scripts/ci/wasm-ble-gatt-smoke.mjs target/wasm-node --nordic --pcap=peer.pcap
node scripts/ci/wasm-ble-gatt-smoke.mjs target/wasm-node --nordic --miss
```

The pinned Arduino sketch first advertises on channel 39. The nRF52840
receives the manufacturer data through RADIO and returns an inverted tag
and incremented counter on the three primary channels. Check the C3 UART
against the Nordic RAM values. The control listens on channel 37 and
must miss the first transmission during the same 300 ms simulation.

This exercises primary advertising and scanning in shared virtual time.
It does not measure RF sensitivity or connection behavior.

## Co-channel interference

Run `node scripts/ci/wasm-ble-gatt-smoke.mjs target/wasm-node --nordic --collision`
to add a second, synchronized Nordic responder. Both responses must appear
in the transmit capture. Neither may reach the C3 scan callback.

Set `config: { drop_collisions: true }` on the world's `ble_air` link to
discard overlapping timed transmissions from different radios on the
same channel. The interval ends at the last bit at 1 Mbit/s. Packets may
touch without overlapping. The default remains lossless. The model uses
the existing 64-frame channel history and cannot revoke a packet a receiver
already consumed. It has no signal strength, capture or adjacent-channel model.

## Repeatable packet loss

Set `config.loss_probability` on `ble_air` to a number from 0 to 1.
The medium uses `rf.seed` (default 0) and one random draw per timed
transmission. All receivers see the same loss decision. The transmit
capture still includes dropped packets. This models shared interference
without predicting the signal strength at individual receivers.

The smoke script uses 50% loss for these two runs. Seed 0 passes the
initial advertisement. Seed 1 drops it before the Nordic radio hears it.

```sh
node scripts/ci/wasm-ble-gatt-smoke.mjs target/wasm-node --nordic --loss-seed=0
node scripts/ci/wasm-ble-gatt-smoke.mjs target/wasm-node --nordic --loss-seed=1 --expect-loss
```
