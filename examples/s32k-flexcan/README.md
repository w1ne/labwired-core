# S32K3 FlexCAN mailbox replay

Build with Arm GNU GCC and a local checkout of
[hal_nxp](https://github.com/zephyrproject-rtos/hal_nxp/tree/988839a3418edcb251d18bdb511bce74702925fc/mcux/mcux-sdk-ng).
The build links unmodified NXP MCUXpresso FlexCAN 2.16.1 (BSD-3-Clause).
It uses the MCXE31B shared register layout for the mailbox API. The two
local headers supply the minimal platform definitions. The application
sets up the module directly and polls the stock driver. No vendor source
or firmware binary is bundled.

```sh
make -C examples/s32k-flexcan SDK=/path/to/hal_nxp/mcux/mcux-sdk-ng
cargo test --locked -p labwired-core --test world s32k_flexcan_driver_replay -- --ignored --nocapture
```

S32K388 CAN0 sends a J1939 EEC1 frame, then requests DID F190.
The bus harness drops the first negative response. The client must time
out, retry and receive NRC 31. It then verifies eight 64-byte FD+BRS
echoes word for word. Both CPUs must write 0x600d at 0x2040f000. Failure
stores the C source line. Two runs compare every frame and its simulated
cycle for the complete replay.

S32K388 addresses and IRQ groups follow S32K388_FLEXCAN.h and
S32K388_COMMON.h. CAN0–2 have 96 classic mailboxes each, CAN3–7 have 64.
The [NXP data sheet](https://www.nxp.com/docs/en/data-sheet/S32K3xx.pdf)
lists 12 FlexCAN instances on S32K389. Its experimental polling fixture
uses the [Renode memory map](https://github.com/renode/renode/blob/4494e65c2ffbd11a8f7e950aabc779a50ce5383f/platforms/cpus/nxp-s32k389.repl)
(MIT) and exercises CAN8. The responder polls NVIC pending IRQ60 on each
transmit, clears the mailbox flag and checks pending clear. This exercises
routing without requiring an interrupt handler.

Cross-checked all 12 bases against both Flexcan_Ip_apxBase and FlexcanBase.5
in the [S32K389 example ELF](https://github.com/KJ-Sagar/qemu_s32k3/blob/cdb954c9476ee845e5c8821c15e6f4b71b58f827/ELF/s32k389/FlexCAN_Ip_Example_S32K389.elf)
(SHA256 `1a24f770203ab8ed1a51da5e50bbb08ea74297e1b1dc5f13d743ef0883f8a277`).
GNU Arm readelf shows S32K389_COMMON.h and S32K389_FLEXCAN.h from
BaseNXP_TS_T40D34M70I1R0. The 39 FlexCANn_g_IRQn debug constants and
handler symbols give group 0 for errors and subsequent groups for each
32 mailboxes. This is compiled header evidence. The example remains
separate from supported board profiles.

Scope covers functional mailbox transport, masks, locking, overrun,
grouped flags, freeze and injected bus-off with software reset.
The free-running counter uses the machine clock. This fixture does not
test bit timing, arbitration, RX FIFO, DMA, automatic error confinement,
the S32K RTD startup sequence or silicon timing.
