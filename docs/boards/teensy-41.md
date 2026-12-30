# Teensy 4.1 (NXP MIMXRT1062)

[The board system](../../configs/systems/teensy-41.yaml) and the
[local example](../../examples/teensy-41/system.yaml) use the
[MIMXRT1062 profile](../../configs/chips/mimxrt1062-teensy41.yaml).

## Smoke checks

Follow the [build and run instructions](../../examples/teensy-41/README.md).
The UART image sends `OK` through Serial1 (LPUART6). The separate GPIO
fixture toggles the D13 LED on GPIO7 bit 3. Both enter via the IVT at
`0x60001000`. These manual simulation checks skip ROM boot and pad setup.
There is no silicon comparison.

ADC1 and ADC2 (`imxrt_adc`) convert solved analog nets on the 18 analog header
pins A0..A17. The test
`teensy41_ntc_diode_divider_reach_adc1_and_adc2_end_to_end`
(`crates/core/tests/analog/cosim_teensy41_analog.rs`) drives a Beta NTC divider
on A0 (GPIO_AD_B1_02, ADC1 IN7), a diode load line on A16 (GPIO_AD_B1_04, ADC1
IN9) and a resistor divider on A12 (GPIO_AD_B1_14, ADC2 IN3), and reads each
solved voltage back from `R0`. No firmware runs in that test: it writes the
software-trigger register sequence (CFG, GS.CALF clear, GC.CAL, HC0) with the
Teensyduino mode fields. Teensyduino `analog_init()` also sets `CFG.ADHSC`,
`GC.AVGE` and the CCGR1 ADC gates; the test does not write those.

The ADC model does not check the CCM clock gate (CCGR1) or IOMUXC pad
configuration. Hardware triggering, averaging, compare and DMA modes
are outside this test.
