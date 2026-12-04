# Required Documents — Apollo4 Plus EVB

Authoritative sources used by this example (retrieved 2026-11-29):

| Doc | Title | Used for |
| :--- | :--- | :--- |
| `apollo4p.h` | Ambiq CMSIS device header for the Apollo4 Plus (AmbiqSuite; mirrored in `zephyrproject-rtos/hal_ambiq` `CMSIS/AmbiqMicro/Include/apollo4p.h`) | every peripheral `*_BASE`; `IRQn_Type` (UART0-3 = 15-18); `GPIO_Type` (PINCFGn, PADKEY, RD/WT/WTS/WTC/EN/ENS/ENC, IEOBS/OEOBS, interrupt banks) and its PINCFG bit fields and enums (FNCSEL per pin, INPEN, RDZERO, OUTCFG, PULLCFG, `GPIO_PADKEY_PADKEY_Key` = 0x73); `PWRCTRL_Type` (MCUPERFREQ, DEVPWREN/DEVPWRSTATUS bit positions, AUDSSPWREN); `UART0_Type` (PL011 register layout, CR.CLKEN/CLKSEL, FR bits) |
| [Apollo4 Plus SoC Datasheet v1.6](https://contentportal.ambiq.com/documents/20123/388415/Apollo4-Plus-SoC-Datasheet.pdf) | Ambiq | GPADC 12-bit SAR, 1.19 V reference, 8 external channels and GPIO pad function names; ADC timing and errata requirements |
| [Apollo4 Family Programmer's Guide v7](https://ambiq.com/wp-content/uploads/2022/10/Apollo4-Family-Programmers-Guide.pdf) | Ambiq | Table 48 maps ADCSE0..7 to GPIO19..12; GPADC slots and channel setup |
| [Apollo4 Plus Silicon Errata](https://ambiq.com/wp-content/uploads/2022/04/Apollo4-Plus-Silicon-Errata-List.pdf) | Ambiq | ADC clock/tracking-time restrictions applied by the supported scan model |
| `am_hal_adc.c` / `am_hal_adc.h` | Ambiq `ambiqhal_ambiq`, `ambiq-stable/mcu/apollo4p/hal` | CFG clock/trigger setup, slot configuration, software-trigger key `0x37`, FIFO sample layout and fixed-point format |
| `am_reg_base_addresses.h` | hal_ambiq `mcu/apollo4p/regs` | MRAM 2048 KiB at 0x0; TCM 384 KiB at 0x1000_0000; SSRAM0/EXTRAM/SSRAM1 sizes (RAM_TOTAL_SIZE 2816 KiB) |
| Zephyr `dts/arm/ambiq/ambiq_apollo4p.dtsi` | Apollo4 Plus SoC devicetree (main) | application flash at 0x0001_8000 (`flash0`), UART0 IRQ 15, GPIO bank IRQs 56-59, GPIO block size |
| Zephyr `boards/ambiq/apollo4p_evb` (`apollo4p_evb.dts`, `apollo4p_evb-pinctrl.dtsi`, `doc/index.rst`) | Apollo4 Plus EVB board support (main) | LED0-2 on GPIO30/90/97 active low, BTN0/1 on GPIO18/19 active low with pull-up, UART0 TX GPIO60 / RX GPIO47, console 115200 8N1 |
| Renode `AmbiqApollo4_GPIO.cs` | renode-infrastructure (v1.17.0 era) | cross-check only: PINCFG reset value 0x3 (FNCSEL GPIO), PADKEY gating of PINCFG writes, RD gated by INPEN/RDZERO, pins 105-127 virtual |
| Ambiq AMAP4PEVB / AMAP42KP-KBR product listings (Ambiq Apollo4 hardware guide; DigiKey/Mouser) | | board ordering code AMAP4PEVB carries the AMAP42KP-KBR (146-ball BGA) |

The chip descriptor (`configs/chips/amap42kp.yaml`) carries the same values
transcribed with its own citations; this package does not restate them.

The EVB schematic is not needed for this test's ADC wiring: the board-level
test uses the SoC's documented ADCSE pad map and adds only internal modelled
devices, not external EVB connections.

Open items: the boot ROM / SBL, CLKGEN, the PL011 `CR` storage gap and the
unmodelled ADC timing/calibration physics/interrupt/DMA and other SoC blocks
remain outside the current model.
