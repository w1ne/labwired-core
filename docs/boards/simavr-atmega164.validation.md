# Imported ATmega164 onboarding smoke

This profile measures bounded AVR8 instruction execution and SRAM access
against the imported 16 KiB flash / 1 KiB SRAM geometry, with SRAM at
`0x0100..0x04FF`. The fixture increments a volatile SRAM counter, and the smoke
asserts the bounded `max_steps` stop after 100,000 instructions. It makes no
peripheral or board-I/O claims: timers, USART0/1, SPI, TWI, analog comparator, JTAG, GPIO ports, EEPROM and the watchdog are not exercised by this smoke. The ADC input side is tested separately: `crates/core/tests/analog/cosim_avr_atmega328p_analog.rs` routes solved NTC and diode voltages to ADC0 (PA0) and ADC1 (PA1) on this profile.

The run assumes an ideal power rail; power-on and brown-out behavior are not
measured. Build the fixture with
[`scripts/build_classic_mega_cpu_smoke.sh`](../../scripts/build_classic_mega_cpu_smoke.sh).
Result JSON, JUnit assertions, simulator logs, and the snapshot are under
[`docs/coverage/renode-onboarding/metrics/simavr-atmega164/`](../coverage/renode-onboarding/metrics/simavr-atmega164/).
This is local CLI smoke evidence against the imported manifest, not full
ATmega164 coverage or hardware confirmation.
