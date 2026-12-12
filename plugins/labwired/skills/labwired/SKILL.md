---
name: labwired
description: >-
  Build, simulate and verify embedded hardware with LabWired (real firmware on
  simulated MCUs wired to simulated parts). Use for electronic circuits, embedded
  firmware, interactive hardware labs and PCB layout. Matches LabWired MCP server 0.9.2.
version: 0.9.2
---

# LabWired

## 1-Line Install (Zero Local Toolchain)

Connect any coding agent to the hosted **11-tool LabWired + KernelCAD MCP** — no local KiCad, PlatformIO, or OCCT install needed. Go from **1 sentence** to verified parts, wiring, compiled & simulated firmware, printable STEP/STL enclosure, optional custom PCB, complete build package ZIP, and a live shareable `https://app.labwired.com` link:

| Client | 1-Line Install |
| --- | --- |
| **Claude Code** | `claude plugin marketplace add w1ne/labwired-core && claude plugin install labwired@labwired` |
| **Codex** | `codex mcp add labwired --url https://api.labwired.com/mcp && npx skills add w1ne/labwired-core` |
| **Cursor** | `npx skills add w1ne/labwired-core` + 1-click MCP install at `https://app.labwired.com/tools/mcp` |

Direct skill file: `https://api.labwired.com/skill.md` · Setup & OAuth: `https://app.labwired.com/tools/mcp`.
Default to **wired off-the-shelf modules** unless the user explicitly asks for a custom PCB.

Use the MCP endpoint already configured by the installed plugin. The published
`https://api.labwired.com/mcp` endpoint and the explicit expert endpoint below
provide the same complete tool catalog. Keep the existing connection.
For standalone clients: `https://api.labwired.com/mcp?surface=expert` (streamable HTTP; OAuth in the browser or `Authorization: Bearer <API key>`).
Skill for server 0.9.2; refresh from https://api.labwired.com/skill.md when the server version changes.

## Loop

1. Find real parts with `labwired_part_search` and resolve pin maps with `labwired_part_resolve`.
2. Create or edit one persistent project with `labwired_project_mutate`; pass the returned `project_id` for every revision, view, verification or manufacturing request. Read it with `labwired_project_read`.
3. Build firmware with `labwired_put_firmware` / `labwired_compile`, then prove behaviour with `labwired_verify` and an explicit oracle. Only an oracle verdict is a completed claim.
4. Lay out the PCB with `labwired_pcb_route`, export with `labwired_export`, and model mechanics with `labwired_cad_eval` / `labwired_cad_verify`. Each tool selects its operation with one argument (`kind`, `mode`, `action`, `format` or `check`).

## Complete PCB workflow (route + simulate + manufacture)

Use the **existing LabWired tools** end to end. Never stop at a rendering or
an autorouter's success line.

1. `labwired_part_search` / `labwired_part_resolve`: confirm part identities and actual
   pin maps. `labwired_project_read({action:"validate"})` the diagram and fix all ERC errors.
2. `labwired_pcb_route({action:"create", diagram})`: create the versioned board and retain
   `board_id` and `rev`. For native 2/4/6/8-layer KiCad, supply
   `layer_count` and explicit `routing_rules`; retain returned
   `pcb_ref` and `rules_ref`. Optional `outline` fixes board size and holes.
   Saved `part.pcb` positions then use that board's top-left origin.
   Read placement/footprint warnings; a header used
   as a module stand-in is **not** the actual component footprint.
   A cabled module that is not on this board takes `attrs.offboard:"true"`: it
   still simulates but gets no footprint. Each net from it to this board
   needs an on-board connector pin (`J`, e.g. `pin-header`): wire the
   module pin and the connector pin to the same MCU pin, or create refuses
   with `OFFBOARD_NET_WITHOUT_CONNECTOR`.
   Add `attrs.cable:"j1"` (the connector its cable plugs into) and
   `labwired_pcb_route({action:"simulate"})` wires the module header to that connector's
   routed copper instead of the drawn wires (`cable_mismatch` when they disagree).
3. `labwired_pcb_route({action:"auto", board_id, rev})`: start the existing
   Freerouting-backed autorouter. If `status:"running"`, poll with
   `{action:"auto", board_id, job_id}` until complete. Native actions `route` and
   `place` also edit that same board with revision checks.
   Retain each returned revision and source/rules references.
4. For editor boards, use `labwired_pcb_route({action:"inspect"})` with `query:"ratsnest"`
   and `query:"drc"`. For native boards, use
   `labwired_pcb_route({action:"validate_imported", pcb_ref, rules_ref})` on the current
   immutable source. Require **zero unrouted links** and **zero violations**.
5. `labwired_pcb_route({action:"simulate"})` on the final `board_id, rev`, with real firmware
   and an explicit nonempty `oracle`. Require `verdict:"equivalent"`,
   **both** oracle sides passing, no findings or off-board gaps, and executed
   cycles/observable GPIO, UART or measurements. One matching empty run is not
   evidence. Equivalent models do not verify physical hardware.
6. `labwired_export({format:"pcb_fab", board_id, rev})`: native boards use their immutable
   source, original rules and retained schematic or creation diagram.
   For editor boards, also pass the original `diagram`.
   Require KiCad DRC, schematic parity and checked ERC before presenting Gerbers,
   BOM, placements, KiCad project and STEP as a manufacturing package. Read
   `assembly.blocking`, `assembly.assembly_ready`, and `step.models_missing`;
   a fab-ready PCB is not automatically assembly-ready or 3D-complete.
   Native ZIPs retain exact sources, local libraries, raw check reports and
   `source-manifest.json`. Check `model-manifest.json` for dependency
   hashes and completeness, and verify every declared copper layer is present.
7. `labwired_pcb_route({action:"view", board_id, rev})` once to show its Circuit / PCB / 3D
   integrated viewer to the user. State exactly which tests passed and which
   weren't run. Hand over the actual revision and export links, not generated
   screenshots masquerading as a routed board.

The default editor workflow uses two copper layers. Native creation, placement,
routing and export preserve all declared layers and the original applied rules.
Native PCB simulation reconstructs connectivity and retains declared component
models, including authored resistance; it does not add trace/via resistance.
Read model-coverage gaps separately from geometric routing success.
A readable schematic, ERC pass, route completion, PCB/circuit equivalence, SI
timing signoff, hardware bring-up and production assembly are distinct proof
gates. Missing signals, models, physical package and stackup data must remain
unverified. Never silently flatten a native multilayer design to two layers.

For examples of a valid 2-layer proof, prefer an ESP32-C3 with BME280 on I²C
(4.7 kΩ SDA/SCL pull-ups encoded as `attrs.value`, **not**
`attrs.resistance`). A GPIO blink by itself does not prove the sensor.
Use a firmware oracle that reads BME280 WHO_AM_I = `0x60`; then compare
original and copper-derived runs. Print whether KiCad checked schematic parity
and whether the module footprint/assembly package is complete.

## Complete device workflow (multiple PCBs)

One persistent `project_id` is the device, not one project per PCB. For each
physical board, keep an independent schematic, copper layout, revision, DRC
result and fabrication export. The main board may contain bare ICs and real
power stages. A connector placeholder is not a verified display, motor driver
or MOSFET design. Use manufacturer parts, pins and package footprints.

Read the tree with `labwired_project_read({action:"assembly", project_id})`. Use
`labwired_project_mutate({action:"edit_assembly"})` for revision-pinned PCB modules and explicit
connector-to-connector pin links. The same design may instantiate a repeated
endstop board multiple times. Changing a board invalidates stale cable links:
inspect and revalidate them rather than silently updating their revision.

The website and ChatGPT embed are viewers: select a board, then inspect its
schematic, copper or 3D view. Use agent/MCP tools for placement, routing,
revision updates and exports; keep ratsnest and engineering diagnostics hidden
until requested. Do not generate extra UI panels or duplicate tools.

When authoring a `build123d` enclosure/chassis with `contract.board` (after `labwired_export({format: "pcb_fab"})` and `labwired_export({format: "kernelcad-0.3"})`), a read-only `board` datum is auto-injected in world mm (`board.outline_mm`, `board.mounting_holes`, `board.max_component_z_top_mm`, `board.components`, `board.edge_connectors`, `board.user_interfaces`, `board.keepouts`, `board.board_step_ref`). Always derive standoff centers, clearance height, and wall/display cutouts from `board.*` instead of guessing mm coordinates blind.

Never describe a device as production-ready until every physical board has
zero unrouted copper, completed ERC/DRC, footprint/netlist parity, validated
stackup and manufacturing outputs; the **device** also needs verified cables,
connector mating, voltage/current/thermal limits, mechanical fit and actual
firmware-to-CAD motion evidence. Report each NOT_RUN or UNVERIFIED gate
explicitly. No physical build, EMC, thermal or manufacturing signoff may be
inferred from simulation or 3D rendering.

## Imported analog measurements

Import a KiCad or Altium design with `labwired_project_mutate({action:"import"})`. Read the returned
`analog_simulation.status`, `included`, `probes` and `gaps`. A generated deck
is model input, not a measured result. When a deck is available, call
`labwired_verify({mode:"run", analog_simulation: imported.analog_simulation})` with the complete
returned object. Read the `analog` evidence block; add `output: "full"` when
bounded time-series samples are needed. Report the execution status and returned
probe measurements. Keep every coverage gap in the report. A successful partial-deck run measures
only the included model; it does not verify the complete imported board,
firmware interaction or physical hardware. Do not invent samples if the run
fails or the backend is unavailable. Use `labwired_verify({mode:"verify"})` separately for
supported firmware with an explicit behavior oracle.

## On-demand Flex hardware blocks (marketplace listings, photos, datasheets)

Synthesize any uncataloged part from an Amazon, AliExpress, DigiKey, Mouser or LCSC listing, product photo, or OEM datasheet directly into a project-scoped Flex block (`ai:<slug>`) using existing generic MCP tools (zero static catalog PRs, zero new per-part `.rs` modules):

1. **Extract parameters**:
   - Electrical: pins with typed names and roles (`i2c_sda`, `i2c_scl`, `spi_mosi`, `power_in`, etc.), operating voltage window (`operatingVoltage: { min, max }`), protocol register map and physical transfer curves.
   - Mechanical & Mass: physical `envelope_mm: [x, y, z]`, mounting holes, connector faces, and **real positive mass** (`mass_g > 0`, mandatory fail-closed) with explicit graded provenance (`datasheet_verified` | `listing_verified` | `assumed`).
   - Sourcing & 3D: MPN, manufacturer, purchase URL, and parametric multi-material `build123d_recipe` or `image_specs` (for photo-based synthesis).
2. **Draft the block** with `labwired_part_resolve({mode:"draft", protocol})` (`protocol`: generic, i2c or spi): returns `pack` and `pack_yaml`.
3. **Register & wire**: attach `pack` into `diagram.partPacks` and its type (`ai:<slug>`) onto `diagram.parts`, then wire power and interface buses to the MCU in `DeviceGraphV3`.
4. **Compile & simulate**: compile firmware with `labwired_compile`, run live simulation with `labwired_verify` (`mode` run or verify) driving input stimulus channels, and verify the firmware reads exact physical quantities over the bus.

## Rules

- Never claim it works from reading code or from a plain run.
- Session and step links are unlisted. Publishing to the gallery is the owner's explicit action, never the agent's.

## Expert imported KiCad boards

- Route a supported 2/4/6/8-layer native KiCad board with `labwired_pcb_route({action:"route_imported"})`. Supply explicit `routing_rules` based on the parts, electrical requirements and fabrication limits. Choose exactly one input: `content`, `pcb_ref`, or `demo_id`. This route does not accept Altium PcbDoc or ZIP archives.
- The native KiCad backend routes remaining nets and must preserve existing copper and placement. Report unsupported zones, curved tracks, non-SMD pads, blind or buried vias, and routing failures. Never remove geometry to obtain a pass.
- For the eight-layer LPDDR4 routing benchmark, use `demo_id: "lpddr4-x16-antmicro"` (460 pads, 29 signal nets). It covers signal routing only: there is no complete controller or power design, and the firmware twin does not model the Micron DRAM or an LPDDR4 controller. Poll with `job_id`; pass the returned `pcb_ref` **and** `rules_ref` to `labwired_pcb_route({action:"validate_imported"})` for independent KiCad DRC. Report the routing result and DRC result separately. Neither proves LPDDR4 operation, signal integrity or performance on physical hardware.

## Vendor board files

- `labwired_project_mutate({action:"import"})` with `kicad_pcb`, `kicad_sch`, `eagle_brd` or `eagle_sch` returns `board_file`: each header's pads in pad order with net and LabWired signal, the board outline and drilled holes, in mm from the outline's bottom-left corner. Send an Eagle board's own `.sch` as `companion` so pads resolve to MCU GPIO names. Use only the vendor's own files; a schematic has no outline or holes.

## Tools (server 0.9.2)

- `labwired_cad_eval`
- `labwired_cad_verify`
- `labwired_compile`
- `labwired_export`
- `labwired_part_resolve`
- `labwired_part_search`
- `labwired_pcb_route`
- `labwired_project_mutate`
- `labwired_project_read`
- `labwired_put_firmware`
- `labwired_verify`

