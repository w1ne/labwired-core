# Apollo4 Plus EVB — LabWired example

The [Ambiq Apollo4 Plus EVB](https://ambiq.com/apollo4-plus/) (ordering code
**AMAP4PEVB**): an **AMAP42KP-KBR** Apollo4 Plus SoC (Cortex-M4F, up to
192 MHz, 2 MiB MRAM, 2.75 MiB RAM) with an on-board SEGGER J-Link. The board
has a bare-register UART+LED smoke and the first Apollo4 Plus mixed-signal
example; other unsupported SoC blocks remain declared stubs.

## What runs here

A bare-register smoke firmware (`crates/firmware-apollo4p-evb-smoke`) that:

- powers the **UART0** domain (`PWRCTRL_DEVPWREN.PWRENUART0`) and polls
  `DEVPWRSTATUS.PWRSTUART0`, as `am_hal_pwrctrl_periph_enable` does,
- unlocks the pads (`GPIO_PADKEY = 0x73`), muxes **GPIO60** to UART0 TX and
  **GPIO47** to UART0 RX (`FNCSEL 4`), makes **LED0 GPIO30, LED1 GPIO90,
  LED2 GPIO97** push-pull outputs (driven high = off first, input buffer on
  for read-back) and **BTN0 GPIO18 / BTN1 GPIO19** inputs on the 24K
  pull-up, then relocks,
- selects the 24-MHz UART clock (`CR.CLKSEL = 1`) and derives the UART0
  divisors from it — `IBRD = 13`, `FBRD = 1` for 115200 8N1,
- reads the core performance mode from `PWRCTRL_MCUPERFREQ` (LP, 96 MHz),
- walks the three LEDs (active low) with single-bit `WTC`/`WTS` strobes and
  prints each pad level read back through `RD` plus the lit-LED mask, checks
  that each bank's `WT` latch holds exactly its LED bit,
- prints the two buttons' pad levels (released = 1 on the pull-up), then
  heartbeats with LED0 lit.

The image is linked at `0x0001_8000`, after the secure bootloader, so the
same ELF is laid out the way the Apollo4 Plus SBL expects. The simulator
fast-boots it at that vector table.

### Stock Zephyr hello_world

`tests/fixtures/amap42kp-zephyr-hello.elf` is the **unmodified** upstream
Zephyr v3.7.0 `samples/hello_world` for `apollo4p_evb` (rebuild:
`crates/firmware-apollo4p-zephyr/build.sh`). `zephyr-hello.yaml` asserts the
boot banner and `Hello World! apollo4p_evb/apollo4p`. On the way the
AmbiqSuite HAL runs unpatched: `am_hal_pwrctrl_low_power_init` powers the
domains through PWRCTRL, flushes and invalidates the DAXI (the `apollo4_cpu`
block at `0x4800_0000`, polling `DAXIREADY`, with a `SYNC_READ` bus flush at
`0x47FF_0000`), and `am_hal_delay_us` spins in the boot ROM's
`br_util_delay_cycles` at `0x0800_009D`.

### Mixed-signal ADC coverage

`analog-ntc-diode-system.yaml` connects two generic device netlists to the
Apollo4 Plus GPADC inputs: a Beta-parameter NTC divider to ADCSE2/GPIO17 and a
Shockley diode load line to ADCSE3/GPIO16. Both use a 1 V rail so their solved
voltages remain below the ADC's fixed 1.19 V reference. The co-simulation test
checks each circuit against an independent equation, then checks the 12-bit
FIFO result reached through the board's ADC pad map.

The supported software-scan path requires CFG.CLKSEL=HFRC_24MHZ and
SLnCFG.TRKCYC >= 0x20 (37 total tracking cycles), matching the Apollo4 Plus
errata restrictions. The HAL sets CALCTRL.ISODLY and CALCTRL.RESETDLY to
0x3FF to reduce startup latency; those values do not gate conversion. Conversion
time, calibration physics, interrupts, DMA and internal ADC sources are outside
this model's scope.

## Build and run

```bash
# from the repository root
cargo build -p firmware-apollo4p-evb-smoke --release --target thumbv7em-none-eabi

./target/release/labwired test \
  --script examples/apollo4p-evb/io-smoke.yaml \
  --output-dir out/apollo4p-evb-smoke --no-uart-stdout

cargo test -p labwired-core --test analog cosim_apollo4p_evb_analog::
```

Interactive run (UART to stdout):

```bash
./target/release/labwired \
  --firmware target/thumbv7em-none-eabi/release/firmware-apollo4p-evb-smoke \
  --system configs/systems/apollo4p-evb.yaml \
  --max-steps 400000
```

Expected output (first beats):

```text
APOLLO4P EVB SMOKE
cpu=cortex-m4f uart=uart0
pwr perf=lp uart0_pwr=1
uart0 clksel=1 clk=24000000 ibrd=13 fbrd=1
led=led0 on rd=0 lit=1
led=led0 off rd=1 lit=0
led=led1 on rd=0 lit=2
led=led1 off rd=1 lit=0
led=led2 on rd=0 lit=4
led=led2 off rd=1 lit=0
wt0=1 wt2=1 wt3=1
btn0=1 btn1=1
hb=0 led0=0 led1=1 led2=1
hb=1 led0=0 led1=1 led2=1
...
```

## Board facts used

| Item | Value | Source |
| :--- | :--- | :--- |
| MCU | AMAP42KP-KBR (Apollo4 Plus, 146-ball BGA) | Ambiq AMAP4PEVB listing; Zephyr `apollo4p_evb` doc |
| Core / clock | Cortex-M4F, 192 MHz max; boots in LP mode (96 MHz) | `apollo4p.h` MCUPERFREQ enums |
| MRAM | 2 MiB @ 0x0; SBL owns 0x0-0x17FFF; application @ 0x00018000 | `am_reg_base_addresses.h`; Zephyr `ambiq_apollo4p.dtsi` flash0 |
| RAM | TCM 384 KiB @ 0x10000000, then SSRAM0 1 MiB, DSP RAM 384 KiB, SSRAM1 1 MiB (2816 KiB contiguous) | `am_reg_base_addresses.h` |
| LEDs | LED0 GPIO30, LED1 GPIO90, LED2 GPIO97, active low | Zephyr `apollo4p_evb.dts` |
| Buttons | BTN0 GPIO18, BTN1 GPIO19, active low, pull-up | Zephyr `apollo4p_evb.dts` |
| Console UART | UART0 TX GPIO60 / RX GPIO47 (FNCSEL 4), 115200 8N1, J-Link VCOM | Zephyr `apollo4p_evb-pinctrl.dtsi`, `doc/index.rst`; `apollo4p.h` FNCSEL enums |
| GPADC | 12-bit SAR, 1.19 V reference, 8 external ADCSE inputs; ADCSE0..7 on GPIO19..12 | Apollo4 Plus datasheet §13; Programmer's Guide Table 48 |

## Explicitly not claimed

- The **secure bootloader** is not present; the engine enters the ELF at
  its `0x0001_8000` vector table, which is where the SBL hands over on
  silicon. The **boot ROM** is only the HAL's helper table
  (`crates/core/roms/apollo4`, clean-room): delay/read/write work, the MRAM
  helpers return -1, and the delay loop is 2 cycles per iteration (3 on
  silicon).
- **Power domains** have no effect: `DEVPWRSTATUS` follows `DEVPWREN` on the
  same access and a peripheral works with its domain off.
- The **UART clock selection** (`CR.CLKEN`/`CR.CLKSEL`) is written as on
  silicon and read back. The imported-system smoke also injects an RX byte,
  checks PL011 `RIS`/`MIS` and NVIC IRQ 15 pending, then reads `DR` and checks
  that the level deasserts.
- The **pad mux** for non-GPIO functions is not routed: `FNCSEL 4` on
  GPIO60/47 is stored, and the console model does not depend on it.
- **GPIO interrupts** are never raised (software can only set/clear STAT).
- PL011 interrupt coverage is limited to TX-empty and RX-nonempty level
  sources. FIFO thresholds, receive timeout, error sources and modem signals
  are not modelled.
- **CLKGEN, MCUCTRL, RSTGEN, IOM0-7, MSPI0-2, timers, STIMER, RTC, WDT,
  security, crypto, GPU/display, SDIO, USB, audio** are declared stubs.

See `VALIDATION.md` for the tier table.
