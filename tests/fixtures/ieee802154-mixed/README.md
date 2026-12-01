# Mixed native/behavioral radio witness

Original CC2538 bare-metal guest (no customer firmware), built with arm-none-eabi-gcc using build.sh. The guest boots from its CCA, configures its actual modeled RF peripheral, receives a ping from a behavioral endpoint, checks payload and FCS status, leaves the model's automatic ACK interval clear, transmits pong, and writes an SRAM mailbox. The host checks both memory and the actual air trace. Run `cargo test -p labwired-core --features event-scheduler --test ieee802154_mixed_world`.

Negative cases: wrong channel/address produce no native reception, corrupt FCS reaches the receive FIFO with CRC_OK clear but firmware refuses to answer. No physical RF or collision fidelity is implied.
