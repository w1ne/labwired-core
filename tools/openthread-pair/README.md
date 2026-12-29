# OpenThread pair on the LabWired radio medium

This Linux smoke test runs two stock OpenThread simulation processes with
separate IPv4 loopback multicast ports. A host bridge sends each PSDU through
the Core IEEE 802.15.4 medium. The peers generate their own ACKs. The child
attaches and pings the leader. Flipping one FCS bit on every frame must break
the next ping. After restoring the link the child stops Thread, starts it
again with its existing dataset, reattaches and pings successfully.

Use Python 3 with pexpect, CMake, Ninja and an external
[OpenThread checkout](https://github.com/openthread/openthread/tree/c6c1a49b3a0a10b5684d4ca4d0cec3b2699215b3)
(BSD-3-Clause). Set OT to its absolute path. From the Core root run

```sh
git -C "$OT" submodule update --init --recursive
cmake -S "$OT" -B "$OT/build-pair" -GNinja -DOT_PLATFORM=simulation -DCMAKE_BUILD_TYPE=Release
cmake --build "$OT/build-pair" --target ot-cli-ftd
cargo build --locked -p labwired-core --example ieee802154_pipe
python3 tools/openthread-pair/check.py "$OT/build-pair/examples/apps/cli/ot-cli-ftd" \
  "${CARGO_TARGET_DIR:-target}/debug/examples/ieee802154_pipe" 615
```

Choose an unused PORT_OFFSET (1–1000) for each run. OpenThread keeps local
simulation settings by offset and node ID. Use the default 33-node build.
This test uses wall-clock stack timers and serialized frame airtime in Core.
It does not measure concurrent RF collisions, MCU timing or commissioning.
