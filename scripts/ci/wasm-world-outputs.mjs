#!/usr/bin/env node
// SPDX-License-Identifier: MIT
// node scripts/ci/wasm-world-outputs.mjs <wasm-bindgen --target nodejs output dir>
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';

const { WasmWorld } = createRequire(import.meta.url)(
  resolve(process.argv[2] ?? 'target/wasm-node', 'labwired_wasm.js'),
);
const read = path => readFileSync(new URL('../../' + path, import.meta.url));
const env = `
name: local-stepper
nodes:
  - {id: real, system: s.yaml, firmware: pulses.elf}
  - {id: disconnected, system: s.yaml, firmware: pulses.elf}
  - {id: bare, system: s.yaml, firmware: pulses.elf}
`;
const input = (id, hz, pin) => ({
  id,
  chip_yaml: read('configs/chips/stm32g071.yaml').toString(),
  system_yaml: `
name: ${id}
chip: c.yaml
cpu_hz: ${hz}
` + (pin ? `
external_devices:
  - id: shaft
    type: stepper
    connection: gpio
    config: {step_pin: ${pin}, dir_pin: PA1}
` : ''),
  firmware: new Uint8Array(read('examples/gpio-net-buses/firmware/signals.elf')),
});
const nodes = [
  input('bare', 32000000),
  input('real', 64000000, 'PA0'),
  input('disconnected', 64000000, 'PA2'),
];
assert.throws(
  () => WasmWorld.new_from_resolved(env, [nodes[0], input('real', 64000000, 'UNKNOWN_PAD'), nodes[2]]),
  /UNKNOWN_PAD/,
);
const world = WasmWorld.new_from_resolved(env, nodes);
try {
  const initial = world.world_signal_report().nodes.real;
  assert.deepEqual(initial.gpio_transitions, []);
  assert.equal(initial.motors[0].position_rad, 0);
  const ref = [{kind: 'gpio', peripheral: 'gpioa', pin: 0}];
  world.watch_logic_signals('real', ref);
  world.step_batch(30000);
  const observed = world.read_logic_edges('real', 0);
  const probe = observed instanceof Map ? observed.get('edges') : observed.edges;
  assert.equal(probe.length, 20);
  const snapshot = world.node_snapshot('real');
  assert.ok(snapshot.peripherals instanceof Map);
  assert.equal(snapshot.gpio_truncated, false);
  const signals = world.world_signal_report();
  const { real, disconnected, bare } = signals.nodes;
  for (const node of Object.values(signals.nodes)) assert.equal(node.gpio_truncated, false);
  assert.deepEqual(snapshot.gpio_transitions, real.gpio_transitions);
  assert.deepEqual(snapshot.motors, real.motors);
  assert.equal(real.motors[0].kind, 'stepper');
  assert.ok(Math.abs(Math.abs(real.motors[0].position_rad) - Math.PI / 10) < 1e-8);
  assert.equal(real.motors[0].current_a, null);
  assert.equal(disconnected.motors[0].position_rad, 0);
  assert.deepEqual(bare.motors, []);
  const pulses = node => node.gpio_transitions.filter(e => e.port === 'gpioa' && e.pin === 0);
  assert.deepEqual(pulses(real), pulses(disconnected));
  assert.equal(pulses(bare).length, 20);
  assert.equal(pulses(real).length, 20);
  for (const [i, edge] of pulses(real).entries()) {
    const cycle = probe[i] instanceof Map ? probe[i].get('cycle') : probe[i].cycle;
    assert.deepEqual(edge, {
      port: 'gpioa', pin: 0, time_ns: Math.floor(cycle * 1e9 / 64e6), high: i % 2 === 0,
    });
    assert.equal(pulses(bare)[i].time_ns, Math.floor(cycle * 1e9 / 32e6));
  }
  assert.deepEqual(world.world_signal_report(), signals);
  assert.throws(() => world.node_snapshot('absent'), /unknown world node/);
} finally {
  world.free();
}
