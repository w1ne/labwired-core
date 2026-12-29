#!/usr/bin/env node
// BLE connection + GATT through the REAL wasm engine (the browser's build),
// not a native test of the same Rust.
//
// Loads a `wasm-pack --target nodejs` build of crates/wasm, hands it the C3
// mask ROM the way the page does (`WasmWorld.register_esp32c3_rom`), builds a
// `WasmWorld` from resolved inputs (`new_from_resolved`, the page's call) with
// the stock Arduino `BLE_notify` GATT server on an ESP32-C3 and a
// `ble_central` "phone", steps it with `step_batch`, and reads the result back
// through `ble_centrals()` and `ble_air_trace()` — every binding the
// playground's BLE panel uses.
//
//   wasm-pack build crates/wasm --release --target nodejs --out-dir <pkg>
//   scripts/ci/fetch-c3-ble-flash.sh fixtures/esp32c3-ble scripts/ci/c3-ble-gatt-notify-flash.sha256
//   node scripts/ci/wasm-ble-gatt-smoke.mjs <pkg>              # phone vs BLE_notify
//   node scripts/ci/wasm-ble-gatt-smoke.mjs <pkg> --two-node   # BLE_client vs BLE_notify
//
// Add --pcap=path.pcap to save the timed BLE transmit history.
// Exit 0 only if the phone connected, discovered the sketch's characteristic,
// read it, wrote it, received notifications and disconnected.
import { createRequire } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const pkg = resolve(process.argv[2] ?? 'target/wasm-node');
const require = createRequire(import.meta.url);
const { WasmWorld } = require(resolve(pkg, 'labwired_wasm.js'));

const read = (p) => new Uint8Array(readFileSync(resolve(root, p)));
const UUID = 'beb5483e-36e1-4688-b7f5-ea07361b26a8';

WasmWorld.register_esp32c3_rom(
  read('crates/core/roms/esp32c3/esp32c3_rom.bin'),
  read('crates/core/roms/esp32c3/esp32c3_drom.bin'),
);

const systemYaml = readFileSync(resolve(root, 'configs/systems/esp32c3-devkit.yaml'), 'utf8');
const chipYaml = readFileSync(resolve(root, 'configs/chips/esp32c3.yaml'), 'utf8');
const flash = (name) => Array.from(read(`fixtures/esp32c3-ble/${name}.bin`));

function checkCapture(world) {
  const bytes = world.ble_air_pcap();
  const frames = world.ble_air_trace();
  const expected = frames.reduce((length, frame) => length + 33 + frame.pdu.length, 24);
  if (!frames.length || bytes.length !== expected) throw new Error('incomplete BLE PCAP');
  const output = process.argv.find((arg) => arg.startsWith('--pcap='));
  if (output) writeFileSync(output.slice('--pcap='.length), bytes);
}

// --nordic uses the pinned advertise/scan sketch against raw nRF52840 RADIO.
// --miss listens on channel 37 during the C3's first channel 39 transmission.
if (process.argv.includes('--nordic')) {
  const miss = process.argv.includes('--miss');
  const board = 'nrf52840-dk';
  const collide = process.argv.includes('--collision');
  if (collide && miss) throw new Error('choose either --collision or --miss');
  const loss = process.argv.find(arg => arg.startsWith('--loss-seed='));
  const seed = loss && Number(loss.slice('--loss-seed='.length));
  if (loss && (miss || collide || loss.endsWith('=') || !Number.isSafeInteger(seed) || seed < 0))
    throw new Error('use a nonnegative --loss-seed alone with --nordic');
  const nodes = [
    { id: 'c3', system_yaml: systemYaml, chip_yaml: chipYaml, firmware: flash('esp32c3-ble-node-flash') },
    {
      id: 'nrf',
      system_yaml: readFileSync(resolve(root, 'configs/systems', board + '.yaml'), 'utf8'),
      chip_yaml: readFileSync(resolve(root, 'configs/chips/nrf52840.yaml'), 'utf8'),
      firmware: Array.from(read(`examples/nordic-ble-peer/build/peer-${miss ? 37 : 39}.elf`)),
    },
  ];
  // Two identical radios respond at the same virtual instant on every channel.
  if (collide) nodes.push({ ...nodes[1], id: 'twin' });
  const world = WasmWorld.new_from_resolved(JSON.stringify({
    schema_version: '1.0',
    name: 'nordic-c3',
    rf: loss ? { seed } : undefined,
    nodes: nodes.map(({ id }) => ({
      id, system: id + '.yaml', firmware: id === 'c3' ? 'c3.bin' : 'peer.elf',
    })),
    interconnects: [{
      type: 'ble_air', nodes: nodes.map(n => n.id), config: loss ? { loss_probability: 0.5 } : { drop_collisions: collide },
    }],
  }), nodes);
  let serial = '';
  const start = Date.now();
  for (let i = 0; i < 240; i++) {
    world.step_batch(200_000);
    serial += Buffer.from(world.drain_uart_output('c3')).toString('latin1');
  }
  const air = world.ble_air_trace().reverse(); // Inspect transmissions in time order.
  const ram = Buffer.from(world.read_memory('nrf', 0x20001000, 12));
  if (air[0]?.channel !== 39) throw new Error('missing C3 advertisement');
  if (collide) {
    if (ram.readUInt32LE() !== 0x600d || air.length < 3 || serial.includes('PEER tag='))
      throw new Error('expected overlapping Nordic replies and no C3 reception');
    for (let i = 1; i < air.length; i += 2) {
      const a = air[i], b = air[i + 1];
      if (!b || a.air_ns !== b.air_ns || a.source === b.source || a.channel !== b.channel)
        throw new Error('expected simultaneous transmissions from distinct Nordic nodes');
    }
  } else if (miss || process.argv.includes('--expect-loss')) {
    if (ram.readUInt32LE() !== 1 || air.length !== 1 || serial.includes('PEER tag='))
      throw new Error('unexpected advertisement delivery');
  } else {
    const reply = serial.match(/PEER tag=(\d+) from=c6:05:04:03:02:01 val=(\d+)\s/i);
    if (ram.readUInt32LE() !== 0x600d || !reply ||
        ram.readUInt32LE(4) !== air[0].pdu[12] || ram.readUInt32LE(8) !== air[0].pdu[13] ||
        Number(reply[1]) !== (ram.readUInt32LE(4) ^ 255) ||
        Number(reply[2]) !== ((ram.readUInt32LE(8) + 1) & 255))
      throw new Error('missing or incorrect Nordic response');
  }
  checkCapture(world);
  console.log(`PASS Nordic seed=${seed} collision=${collide} miss=${miss} frames=${air.length} sim_ns=${world.time_ns()} wall_ms=${Date.now() - start}`);
  world.free();
  process.exit(0);
}

// `--two-node`: the stock `BLE_client` sketch on a second C3 is the central
// instead of the phone; pass/fail on what the client prints.
if (process.argv.includes('--two-node')) {
  const world = WasmWorld.new_from_resolved(
    `
schema_version: "1.0"
name: two-c3-gatt
nodes:
  - { id: client, system: esp32c3-devkit.yaml, firmware: client.bin }
  - { id: server, system: esp32c3-devkit.yaml, firmware: server.bin }
interconnects:
  - type: ble_air
    nodes: [client, server]
`,
    [
      { id: 'client', system_yaml: systemYaml, chip_yaml: chipYaml, firmware: flash('c3-ble-gatt-client-flash') },
      { id: 'server', system_yaml: systemYaml, chip_yaml: chipYaml, firmware: flash('c3-ble-gatt-notify-flash') },
    ],
  );
  const started = Date.now();
  let client = '';
  for (let batch = 0; batch < 3000; batch++) {
    world.step_batch(200_000);
    client += Buffer.from(world.drain_uart_output('client')).toString('latin1');
    world.drain_uart_output('server');
    if ((client.match(/Notify callback for characteristic/g) ?? []).length >= 5) break;
  }
  checkCapture(world);
  const lines = client.split('\n').filter((l) => /BLE|Connected|Found|value|Notify|Setting/.test(l));
  console.log(lines.slice(0, 16).join('\n'));
  console.log(`sim time ${(world.time_ns() / 1e6).toFixed(1)} ms in ${((Date.now() - started) / 1000).toFixed(1)} s wall`);
  const want = [
    ' - Connected to server',
    ' - Found our service',
    ' - Found our characteristic',
    'The characteristic value was: ',
    'Setting new characteristic value to "Time since boot: ',
    'Notify callback for characteristic ' + UUID,
  ];
  let ok = true;
  for (const w of want) {
    const pass = client.includes(w);
    console.log(`${pass ? 'PASS' : 'FAIL'}  client printed ${JSON.stringify(w)}`);
    ok &&= pass;
  }
  process.exit(ok ? 0 : 1);
}

const env = `
schema_version: "1.0"
name: phone-lab
nodes:
  - { id: server, system: esp32c3-devkit.yaml, firmware: server.bin }
interconnects:
  - type: ble_central
    nodes: [server]
    config:
      id: phone
      target_name: ESP32
      script:
        - connect
        - discover
        - read: ${UUID}
        - write: { uuid: ${UUID}, text: hello }
        - subscribe: ${UUID}
        - wait_notify: { count: 3 }
        - disconnect
`;
const world = WasmWorld.new_from_resolved(env, [
  {
    id: 'server',
    system_yaml: systemYaml,
    chip_yaml: chipYaml,
    firmware: flash('c3-ble-gatt-notify-flash'),
  },
]);

const started = Date.now();
let phone;
for (let batch = 0; batch < 2000; batch++) {
  world.step_batch(200_000);
  phone = world.ble_centrals()[0];
  if (phone?.report?.script_done) break;
}
const secs = ((Date.now() - started) / 1000).toFixed(1);
const r = phone.report;
for (const l of r.log) console.log(`[phone ${String(l.t_us).padStart(9)} us] ${l.kind.padEnd(7)} ${l.text}`);
checkCapture(world);
const air = world.ble_air_trace();
console.log(`air trace: ${air.length} frames, latest: ${air[0]?.text}`);
console.log(`sim time ${(world.time_ns() / 1e6).toFixed(1)} ms in ${secs} s wall`);

const chr = r.characteristics.find((c) => c.uuid === UUID);
const checks = [
  ['script finished', r.script_done],
  ['disconnected at the end', r.state === 'disconnected'],
  ['characteristic discovered with a CCCD', chr && chr.cccd_handle != null],
  ['one read of the 4-byte counter', r.reads.length === 1 && r.reads[0].value.length === 4],
  ['write acknowledged', r.writes_acked.length === 1],
  ['>= 3 notifications', r.notification_count >= 3],
  ['air trace carries notifications', air.some((f) => f.text.startsWith('ATT Handle Value Notification'))],
];
let ok = true;
for (const [name, pass] of checks) {
  console.log(`${pass ? 'PASS' : 'FAIL'}  ${name}`);
  ok &&= Boolean(pass);
}
process.exit(ok ? 0 : 1);
