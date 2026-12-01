# Mixed native/behavioral radio witness

Original CC2538 bare-metal guest (no customer firmware), built with arm-none-eabi-gcc using build.sh. The guest boots from its CCA, configures its actual modeled RF peripheral, receives a ping from a behavioral endpoint, checks payload and FCS status, leaves the model's automatic ACK interval clear, transmits pong, and writes an SRAM mailbox. The host checks both memory and the actual air trace. Run `cargo test -p labwired-core --features event-scheduler --test ieee802154_mixed_world`.

Negative cases: wrong channel/address produce no native reception, corrupt FCS reaches the receive FIFO with CRC_OK clear but firmware refuses to answer. No physical RF or collision fidelity is implied.

For direct native reference execution (independent of the new World admission layer):

```sh
cargo run -p labwired-core --features event-scheduler --example ieee802154_mixed_reference -- "$PWD" "$PWD/tests/fixtures/ieee802154-mixed/cc2538-mixed.elf"
```

The example emits JSON lines with the actual SRAM mailbox, native cycles and captured MPDUs. The four-case reference executed on 2026-12-01 against a retained core library; that binary is not a qualification of the newly modified World code.
