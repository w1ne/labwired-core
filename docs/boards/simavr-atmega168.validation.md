# Imported ATmega168 onboarding smoke

The imported system and standalone ATmega168 share the
[ATmega168 core and its validation tests](atmega644p-atmega168.validation.md).
The [current smoke](../../examples/renode-onboarding/simavr-atmega168-smoke.yaml)
uses the ATmega168 build of `megax8-io-smoke.c`. It checks polled USART0,
PB5 transitions and the firmware's `0x7f` result at SRAM address `0x0122`.
UBRR0 = 103 gives 16,640 CPU clocks per 8N1 frame. The 220,000-instruction
budget includes the wait for the full `M168 IO bits=7F\r\n` message.

The integration tests also exercise interrupt-driven I/O on this imported
system. The analog tests route solved NTC and diode voltages to PC0 and
PC1. All assume an ideal supply.

The [earlier onboarding measurements](../coverage/renode-onboarding/metrics/simavr-atmega168/)
document the previous CPU and SRAM smoke. The
[original build script](../../scripts/build_atmega168_cpu_smoke.sh)
reproduces that earlier firmware.
