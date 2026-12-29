# STM32H7 CAN and CAN FD

Build two bare-metal applications with Arm GNU GCC and a local STM32CubeH7
tree. The build uses the vendor FDCAN source directly. No vendor code or
binaries are distributed here. Tested with PlatformIO framework-stm32cubeh7
1.12.1 and its supplied HAL configuration.

```sh
make -C examples/h7-fdcan CUBE="$HOME/.platformio/packages/framework-stm32cubeh7"
cargo test --locked -p labwired-core --test world h7_fdcan_hal_round_trip -- --ignored --nocapture
```

The STM32H753ZI and STM32H743 each configure both controllers using the
stock HAL. Each chip has one 10 KiB SRAMCAN at 0x4000AC00. The two
controllers start at word offsets 16 and 256. The test links H753 FDCAN1
to H743 FDCAN2 using [world.yaml](world.yaml) from the repository root.
Set `config.timed: false` for functional CAN FD delivery. Omit the field for
automatic selection, or set it to true to require timed endpoints. A timed
bus still stops on unsupported FD traffic.

Expect READY and PASS on both UARTs. The H753 sends a rejected ID and
three frames to overflow a two-element FIFO. After recovery the nodes
exchange 32 requests and replies, alternating 8-byte classic and 64-byte
FD with BRS. Firmware checks bytes, filter metadata and TX events. The
test compares both directions of the bus trace, including rejected frames
seen at the controller input. Expect 36 and 33 frames.

The host rate includes 200,000 fixed simulation rounds and idle time.
This is a functional test. It does not measure physical bit timing or
arbitration. The separate timed bus keeps its FD limitation. The model
does not simulate a calibrated timestamp counter, high-priority message
status, external trigger synchronization or TX queue priority arbitration.

Register references are ST RM0433 and the STM32H743xx and STM32H753xx
CMSIS headers. See [the ST driver](https://github.com/STMicroelectronics/stm32h7xx-hal-driver)
for the initialization sequence and the upstream license.
