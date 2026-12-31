#!/usr/bin/env node
// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//
// End-to-end gate for the browser snapshot/restore, fault-experiment and
// coverage entry points, through the real wasm artifact (the wasm-bindgen
// `--target nodejs` package is the same .wasm the playground loads).
//
// Firmware: the committed nRF54L15 smart-ring probe (Cortex-M33, DWARF), which
// prints four I2C WHO_AM_I answers and "probe done" inside 20 000 cycles.
//
//   1. restore then run == straight run (cycles, PC, registers, console);
//   2. fault_experiment gives the lockstep verdict, identically twice;
//   3. coverage maps the run to functions and emits LCOV, live and by replay.
//
// Usage (after `wasm-pack build --target nodejs --dev --out-dir pkg` in
// crates/wasm/):  node scripts/test_browser_fault_coverage_snapshot.mjs

import { readFileSync, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';
import assert from 'node:assert/strict';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(__dirname, '..');
const pkgPath = resolve(repoRoot, 'crates/wasm/pkg/labwired_wasm.js');
if (!existsSync(pkgPath)) {
  console.error(`[lab-tools] ${pkgPath} missing — run wasm-pack build --target nodejs --dev --out-dir pkg in crates/wasm first.`);
  process.exit(1);
}
const { WasmSimulator, WasmWorld } = await import(pkgPath);

// World snapshots retain typed root/CPU objects and sorted peripheral Maps.
// An idle STM32 RTC has rsf_due=u64::MAX; preserve its exact value as text.
{
  const environment = `schema_version: "1.0"
name: world-snapshot
nodes:
  - id: mcu
    system: resolved.yaml
    firmware: resolved.elf
interconnects: []
`;
  const world = WasmWorld.new_from_resolved(environment, [{
    id: 'mcu',
    chip_yaml: readFileSync(resolve(repoRoot, 'configs/chips/stm32f103.yaml'), 'utf8'),
    system_yaml: readFileSync(resolve(repoRoot, 'examples/nrf52840-obd2-scanner/ecu/system.yaml'), 'utf8'),
    firmware: Array.from(readFileSync(resolve(repoRoot, 'tests/fixtures/stm32f103-blinky.elf'))),
  }]);
  try {
    const snapshot = world.node_snapshot('mcu');
    assert.equal(snapshot.schema_version, 1);
    assert.equal(snapshot.cpu.type, 'arm');
    assert.equal(snapshot.cpu.pc, world.get_pc('mcu'));
    assert.equal(snapshot.cpu.pending_exceptions, 0);
    assert.ok(snapshot.peripherals instanceof Map, 'peripheral maps keep their existing JS shape');
    const keys = [...snapshot.peripherals.keys()];
    assert.deepEqual(keys, [...keys].sort(), 'peripheral key ordering remains deterministic');
    const rtc = snapshot.peripherals.get('rtc');
    assert.ok(rtc instanceof Map, 'nested peripheral JSON objects remain Maps');
    assert.equal(rtc.get('rsf_due'), '18446744073709551615');
    assert.equal(rtc.get('anchor_cycle'), 0, 'safe integers stay numbers');
    assert.equal(rtc.get('running'), false);
    assert.equal(world.total_cycles('mcu'), 0n, 'reading a snapshot does not run the machine');
    assert.deepEqual(world.node_snapshot('mcu'), snapshot, 'normalization does not mutate live state');
    assert.throws(() => world.node_snapshot('missing'), /unknown world node 'missing'/);
    assert.deepEqual(world.node_snapshot('mcu'), snapshot, 'an error leaves the World usable');
    console.log('[lab-tools] World snapshot: exact RTC sentinel, numeric safe values, stable objects and Maps');
  } finally {
    world.free();
  }
}

const systemYaml = readFileSync(resolve(repoRoot, 'examples/nrf54l15-smart-ring/system.yaml'), 'utf8');
const chipYaml = readFileSync(resolve(repoRoot, 'configs/chips/nrf54l15.yaml'), 'utf8');
const elf = readFileSync(resolve(repoRoot, 'tests/fixtures/nrf54l15-smart-ring.elf'));
const open = () => WasmSimulator.new_from_config(systemYaml, chipYaml, new Uint8Array(elf), {});
const decoder = new TextDecoder();

function observe(sim) {
  const regs = [];
  for (let i = 0; i < 16; i++) regs.push(sim.get_register(i));
  // snapshot_save doubles as a cycle reading.
  const cycles = JSON.parse(sim.snapshot_save('probe')).cycles;
  return { cycles, pc: sim.get_pc(), regs, console: decoder.decode(sim.drain_uart_output()) };
}

// 1. restore then run == straight run.
const straight = open();
straight.set_peripheral_tick_interval(1);
straight.step_batch(1_000);
straight.drain_uart_output();
straight.step_batch(9_000);
const expected = observe(straight);
assert.match(expected.console, /\[OK\]/, 'the probe prints its answers in this window');

const sim = open();
assert.equal(sim.snapshot_unavailable_reason(), undefined);
sim.set_peripheral_tick_interval(1);
sim.step_batch(1_000);
const saved = JSON.parse(sim.snapshot_save('after boot'));
sim.drain_uart_output();
sim.step_batch(12_345);
sim.feed_uart_input(new TextEncoder().encode('noise'));
const restored = JSON.parse(sim.snapshot_restore(saved.id));
assert.equal(restored.cycles, saved.cycles);
assert.equal(sim.drain_uart_output().length, 0, 'output before the point is not shown twice');
sim.step_batch(9_000);
assert.deepEqual(observe(sim), expected, 'restore then run must equal a straight run');
console.log(`[lab-tools] snapshot: restored to cycle ${saved.cycles}, then matched a straight run at cycle ${expected.cycles}`);

// 1b. A later snapshot still restores after rolling back to an earlier one,
// also after the run took another branch. Before the fix restoring b here
// aborted the wasm ("unreachable": slice index out of range in rebuild_s).
{
  const s = open();
  s.step_batch(1_000);
  const a = JSON.parse(s.snapshot_save('a')).id;
  s.step_batch(1_000);
  const b = JSON.parse(s.snapshot_save('b')).id;
  const atB = observe(s);
  assert.equal(JSON.parse(s.snapshot_restore(a)).cycles, 1_000);
  assert.equal(JSON.parse(s.snapshot_restore(b)).cycles, 2_000);
  assert.deepEqual({ ...observe(s), console: '' }, { ...atB, console: '' }, 'restoring b gives the machine b saved');
  s.snapshot_restore(a);
  s.feed_uart_input(new TextEncoder().encode('other branch'));
  s.step_batch(300);
  s.step_batch(7);
  s.step_batch(300);
  assert.equal(JSON.parse(s.snapshot_restore(b)).cycles, 2_000, 'b restores after another branch');
  assert.deepEqual({ ...observe(s), console: '' }, { ...atB, console: '' });
  console.log('[lab-tools] snapshot: restore a, then b, then b again after another branch');
}

// 2. fault experiment.
const plan = JSON.stringify({
  until_cycle: 20_000,
  faults: [{ at_cycle: 500, kind: 'register_bit_flip', register: 'R0', bit: 3 }],
});
const a = sim.fault_experiment(plan, true);
const b = sim.fault_experiment(plan, true);
assert.equal(a, b, 'same inputs, same report');
const report = JSON.parse(a);
assert.equal(report.verdict, 'output_changed');
assert.equal(report.first_divergence.registers[0].register, 'R0');
const pcFlip = { at_cycle: 500, kind: 'register_bit_flip', register: 'pc', bit: 28 };
const fetch = JSON.parse(sim.fault_experiment(JSON.stringify({
  until_cycle: 20_000, faults: [pcFlip],
}), true));
assert.equal(fetch.verdict, 'output_changed');
assert.equal(fetch.faulted.stopped, null);
// A second fetch fault inside the guest HardFault handler locks up the core.
const crash = JSON.parse(sim.fault_experiment(JSON.stringify({
  until_cycle: 20_000, faults: [pcFlip, { ...pcFlip, at_cycle: 501 }],
}), true));
assert.equal(crash.verdict, 'crashed');
assert.throws(() => sim.fault_experiment('{"until_cycle":10,"faults":[{"at_cycle":1,"kind":"bus_nack"}]}', true), /unknown variant/);
console.log(`[lab-tools] faults: R0 flip -> ${report.verdict}; PC flip -> ${fetch.verdict}; nested fault -> ${crash.verdict}`);

// 3. coverage.
const cov = open();
cov.enable_coverage();
cov.step_batch(20_000);
const r = JSON.parse(cov.coverage_report());
const fn = (name) => r.functions.find((f) => f.name === name);
assert.equal(fn('main').entered, true);
assert.equal(fn('HardFault_Handler').entered, false);
assert.ok(r.statement_percent > 50 && r.statement_percent < 100, String(r.statement_percent));
assert.match(r.lcov, /FNDA:1,main\n/);
assert.equal(r.method, 'live');
// Without recording, the report replays the run from power-on: same answer.
const replay = open();
replay.step_batch(20_000);
const rr = JSON.parse(replay.coverage_report());
assert.equal(rr.method, 'replay');
assert.deepEqual(rr.functions, r.functions, 'replayed coverage == live coverage from boot');
console.log(`[lab-tools] coverage: ${r.covered_statements}/${r.total_statements} lines, ${r.covered_functions}/${r.total_functions} functions (live == replay)`);
console.log('[lab-tools] OK');
