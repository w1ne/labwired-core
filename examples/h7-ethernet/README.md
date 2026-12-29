# STM32H7 Ethernet firmware pair

Build with Arm GNU GCC and a local STM32CubeH7 installation. Tested with
PlatformIO framework-stm32cubeh7 1.12.1, [STM32H7 HAL 1.11.5](https://github.com/STMicroelectronics/stm32h7xx-hal-driver/blob/v1.11.5/LICENSE.md)
and lwIP 2.1.2. The Makefile links the unmodified Ethernet HAL and lwIP
sources from that installation. No SDK files or ELF binaries are bundled.

```sh
make -C examples/h7-ethernet CUBE="$HOME/.platformio/packages/framework-stm32cubeh7"
cargo test --locked -p labwired-core --test world h7_lwip_link_recovery -- --ignored --nocapture
```

H753 requests a DHCP lease from H743, pings it and checks three UDP
echoes. Both nodes then have to observe link loss and recovery via MDIO
before exchanging three more echoes. H753 reads register 7 using Modbus
TCP function 03 and publishes the returned two bytes to the MQTT topic
`test` at QoS 1. The H743 checks the payload and returns PUBACK. Its fixed
DHCP, Modbus and MQTT responders handle only these transactions. The test
uses no host sockets. It compares all packets and their delivery rounds
across two boots, with forwarding every 256 world steps.

The image stores progress at 0x2001F000. Success is 0x600D. Failure is
0x8000 plus the failing C line. Descriptors and data live in D2 SRAM.
Both nodes use polling, software checksums, four normal descriptors per
ring and one buffer per RX frame. The CPU test clock advances once per
poll. IRQ masking, write-one-to-clear, buffer starvation and invalid DMA
addresses have separate register-level coverage.

The MAC models functional transfers on channel 0, Clause 22 PHY reads
and writes at address 0 and link status. It omits wire timing, FCS,
address filtering, checksum offload, PTP, cache effects, jumbo frames and
PHY negotiation delays. Only the MAC RCC gate is enforced. No hardware
performance or full protocol conformance is implied.
