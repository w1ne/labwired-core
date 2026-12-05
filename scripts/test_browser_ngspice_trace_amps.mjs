#!/usr/bin/env node
// SPDX-License-Identifier: MIT
// End-to-end browser WASM contract check for `adapter: ngspice` with
// `trace_volts` + `trace_amps` + `#branch` through the real compiled
// `WasmFlexRuntime.new_from_yaml_with_ngspice_callback` entry point.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const require = createRequire(import.meta.url);
const pkg = require(resolve(root, 'crates/wasm/pkg/labwired_wasm.js'));

const deck = '* Rail\nVsupply rail 0 dc 5\nVsense1 rail load1 0\nRload1 load1 0 100\n.tran 10u 10m\n.end\n';
const manifest = `schema_version: 1
name: browser-wasm-ngspice-trace-amps
ports:
  - { name: power.load, signal: power.load, access: write, kind: number, unit: ohm, initial: 100 }
  - { name: power.rail, signal: power.rail, access: read, kind: number, unit: V }
  - { name: power.current, signal: power.current, access: read, kind: number, unit: A }
cosim_models:
  - id: plant
    adapter: ngspice
    model: ./rail.cir
    step_ns: 500000
    inputs: { r_load: power.load }
    outputs: { v_rail: power.rail, i_load: power.current }
    config:
      input_sources:
        r_load: { element: Rload1, scale: 1, offset: 0, default_value: 100 }
      output_nodes:
        v_rail: { node: rail, scale: 1, offset: 0 }
        i_load: { node: Vsense1#branch, scale: 1, offset: 0 }
        i_supply: { node: Vsupply#branch, scale: 1, offset: 0 }
      trace_volts: [v_rail]
      trace_amps: [i_load, i_supply]
`;

const callback = (requestJson) => {
  const req = JSON.parse(requestJson);
  if (req && req.query === 'source_pins') {
    return JSON.stringify({
      schema_version: 1,
      sources: [{ model_id: 'plant', model_path: './rail.cir', netlist: deck }],
    });
  }
  const r = Number(req.inputs?.r_load ?? 100);
  const current = 5.0 / r;
  return JSON.stringify({ v_rail: 5.0, i_load: current, i_supply: -current });
};

// 1. Positive control: real WASM runtime executes callback and exposes typed V/A channels.
const rt = pkg.WasmFlexRuntime.new_from_yaml_with_ngspice_callback(manifest, callback);
try {
  const pLoad = rt.port_id('power.load');
  const pRail = rt.port_id('power.rail');
  const pCurrent = rt.port_id('power.current');
  assert.ok(Math.abs(rt.read(pRail) - 5.0) < 1e-6);
  assert.ok(Math.abs(rt.read(pCurrent) - 0.05) < 1e-6);

  rt.write(pLoad, 25.0);
  rt.advance_ns(500_000);
  assert.ok(Math.abs(rt.read(pCurrent) - 0.2) < 1e-6);

  const trace = rt.analog_trace_snapshot(0);
  const units = Object.fromEntries(trace.channels.map((c) => [c.name, c.unit]));
  assert.equal(units['plant.v_rail'], 'V');
  assert.equal(units['plant.i_load'], 'A');
  assert.equal(units['plant.i_supply'], 'A');
} finally {
  rt.free();
}

// 2. Negative controls through the exact production WASM callback adapter:
const expectError = (yaml, needle) => {
  let caught = '';
  try {
    const bad = pkg.WasmFlexRuntime.new_from_yaml_with_ngspice_callback(yaml, callback);
    bad.free();
  } catch (err) {
    caught = String(err);
  }
  assert.ok(caught.includes(needle), `expected '${needle}' in: ${caught}`);
};

expectError(manifest.replace('unit: A', 'unit: V'), 'no implicit unit conversion');
expectError(manifest.replace('node: Vsense1#branch', 'node: rail'), 'current traces require a branch vector');
expectError(manifest.replace('node: rail', 'node: Vsense1#branch'), 'voltage outputs cannot read a branch vector');
expectError(
  manifest.replace('      input_sources:\n        r_load: { element: Rload1, scale: 1, offset: 0, default_value: 100 }\n', ''),
  'config.input_sources.r_load is required',
);
expectError(
  `schema_version: 1
name: empty-trace-amps-missing-inputs
ports:
  - { name: power.load, signal: power.load, access: write, kind: number, unit: ohm, initial: 100 }
cosim_models:
  - id: plant
    adapter: ngspice
    model: ./rail.cir
    step_ns: 500000
    inputs: { r_load: power.load }
    config:
      trace_amps: []
`,
  'config.input_sources.r_load is required',
);
expectError(
  `schema_version: 1
name: empty-trace-amps-missing-outputs
ports:
  - { name: power.rail, signal: power.rail, access: read, kind: number, unit: V }
cosim_models:
  - id: plant
    adapter: ngspice
    model: ./rail.cir
    step_ns: 500000
    outputs: { v_rail: power.rail }
    config:
      trace_amps: []
`,
  'config.output_nodes must be a mapping',
);
expectError(
  `schema_version: 1
name: non-empty-config-missing-output-nodes
ports: []
cosim_models:
  - id: plant
    adapter: ngspice
    model: ./rail.cir
    step_ns: 500000
    config:
      input_sampling: previous_boundary
`,
  'config.output_nodes must be a mapping',
);

console.log('PASS: browser WASM ngspice trace_amps & #branch contract verified end-to-end');
