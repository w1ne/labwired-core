# ATmega1284P core validation

The standalone `atmega1284p` and imported `onboarding/simavr-atmega1284p`
systems select the same ATmega1284P model in the AVR interpreter. Both have
128 KiB flash, a two-byte return address, 16 KiB SRAM at `0x0100`, ports A–D
and separate host queues for USART0 and USART1. The test clock is 16 MHz.

The interrupt table and port assignments follow
[Atmel 8059D, Table 10-1 and sections 11–14](https://www.microchip.com/content/dam/mchp/documents/OTH/ProductDocuments/DataSheets/doc8059.pdf#page=59).
The tests use byte PCs, twice the program addresses in the table. The
[ATmega1284P datasheet](https://ww1.microchip.com/downloads/en/DeviceDoc/Atmel-42719-ATmega1284P_Datasheet.pdf)
also gives the pin configurations and register summary.

## Reproduce the firmware checks

The integration tests load the checked-in ELFs. To rebuild both variants,
use AVR-GCC with the ATmega1284P device header and startup code.

```sh
scripts/build_atmega1284p_parity.sh
cargo test -p labwired-core --test avr avr_atmega1284p::
cargo test -p labwired-core --lib cpu::avr::atmega1284p_tests::
```

The parity fixture raises INT2 on PB2, toggles a pin through PINx, and
toggles PB1 from three Timer3 compare A interrupts spaced 3,200 CPU clocks
apart. The host injects `0xA5` after the ready byte. The tests check the
exact interrupt entry sequence, the GPIO outputs and both serial streams.

The register tests check the clock immediately before and after each
Timer1 and Timer3 CTC compare flag, Timer3 matches on both PWM slopes,
and compare inhibition for the first timer clock after writing TCNT3.
See [8059D, section 14.7.2 and TIFR1/TIFR3](https://www.microchip.com/content/dam/mchp/documents/OTH/ProductDocuments/DataSheets/doc8059.pdf#page=138).

| Pin toggled | Input | Pin-change handler | USART0 | USART1 output | PA0 |
|---|---|---|---|---|---|
| PD7 | USART1 | PCINT3 | `RK` | `0xA5` | high |
| PC7 | USART1 | PCINT2 | `RC` | none | low |
| PD7 | USART0 | PCINT3 | `R0` | none | low |

The imported polled smoke separately checks PA0 edges, `0x7F` at SRAM
address `0x0124`, and the entire `M1284P IO bits=7F\r\n` message. With
UBRR0 = 103, 19 asynchronous 8N1 frames take 316,160 CPU clocks. The smoke
allows 220,000 instructions including the polling loop.

## Scope

These are local core checks. They do not establish silicon equivalence,
production MCP behavior or board import support. USART testing observes
frames through host queues. The shared [register tests](../../crates/core/src/cpu/avr/mega_x4_x8_tests.rs)
check the ADC conversion deadline and watchdog reset, masked ICP1 and ICP3
capture, GPIO readback after a NOP and USART clock gating during sleep.
PRR1.PRTIM3 freezes Timer3 counting and input capture until cleared.
Timer3 inherits the shared timer's limits on
external clocking, noise cancellation, forced compare, non-PWM pad modes
and buffered compare writes. The analog comparator and SPM
slots are mapped without event sources. No SPI or TWI device exchange is
claimed.

The [original startup failure](https://github.com/w1ne/labwired-core/tree/d3415de2bf0c220b756f04ff651dc6456ee7d1f4/docs/coverage/renode-onboarding/attempt-history/simavr-atmega1284p/initial-stack-boundary)
and [earlier onboarding measurements](../coverage/renode-onboarding/metrics/simavr-atmega1284p/)
document the history of the imported profile. The firmware tests above
exercise the current core.
