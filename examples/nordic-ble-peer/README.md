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
It does not measure RF sensitivity, interference or connection behavior.
