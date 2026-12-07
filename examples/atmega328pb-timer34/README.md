# ATmega328PB Timer3/Timer4 smoke

This example targets the buyable ATmega328PB-AU profile. Timer3 and Timer4 are
PB-only 16-bit timers at the same data-space addresses as on the ATmega2560
(TCCR3A 0x90, TCCR4A 0xA0, TIFR3/4 0x38/0x39, TIMSK3/4 0x71/0x72), with no
output compare unit C. Their vectors are TIMER3 CAPT/COMPA/COMPB/OVF 33..36
and TIMER4 CAPT/COMPA/COMPB/OVF 42..45 ([DS40001906C](https://ww1.microchip.com/downloads/aemDocuments/documents/MCU08/ProductDocuments/DataSheets/40001906C.pdf)
Table 15-1, §19.11).

The firmware runs Timer3 in CTC mode at clk/64 with OCR3A = 249, so
TIMER3_COMPA (vector 34) fires every 1 ms and toggles PB5. Timer4 runs in
normal mode at clk/1, so TIMER4_OVF (vector 45) fires every 65536 clocks.
After 20 compares the firmware prints `T34_OK` on USART1 if Timer4 overflowed
exactly 4 times (Timer4 starts after Timer3, so its fifth overflow at
327680 clocks falls after the 20th compare at 320000). Every other vector
slot prints `X` and stops.

Rebuild the checked-in ELF and run the integration test:

```bash
examples/atmega328pb-timer34/ci/build.sh
cargo test -p labwired-core --test avr avr_atmega328pb_usart1::atmega328pb_firmware_takes_timer3_and_timer4_vectors
```

The OC3A/OC3B/OC4A/OC4B pads (PD0/PD2/PD1/PD2) and the PD2 output compare
modulator are modelled in `crates/core/src/cpu/avr/oc_pins.rs`.

Not modelled: the T3/T4 external clock inputs, the noise
canceler, `FOCnx` and double-buffered `OCRnx`. Input capture on ICP3 (PE2)
and ICP4 (PE0) is covered by unit tests in `crates/core/src/cpu/avr/timer345.rs`.
This is a simulator result, not a physical-board or silicon capture.
