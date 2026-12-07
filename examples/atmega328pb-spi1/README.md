# ATmega328PB SPI1 smoke

This example targets the buyable ATmega328PB-AU profile. The ATmega328PB has
two SPI units. SPI1 has the SPI0 register layout at data-space 0xAC..0xAE
(SPCR1, SPSR1, SPDR1), SCK1 on PC1, MISO1 on PC0, MOSI1 on PE3, SS1 on PE2,
and raises `SPI1_STC`, vector 40 at word 0x004E
([DS40001906C](https://ww1.microchip.com/downloads/aemDocuments/documents/MCU08/ProductDocuments/DataSheets/40001906C.pdf)
§23, Table 15-1, register summary). A kit wired to the chip's `spi1`
controller is clocked by SPI1 only; `spi` stays on SPI0.

The firmware, with a MAX31855 (chip select PE2, default 25 °C / 22 °C) on
`spi1`:

1. reads the 32-bit frame `01 90 16 00` through SPI1 (steps 1..4, one per
   byte);
2. with the converter still selected, sends one SPI0 byte (reads 0) and then
   one SPI1 byte, which must still be the frame's first byte 0x01 (step 5);
3. sets SPIE1, sends one byte and expects exactly one `SPI1_STC` entry, with
   SPIF1 already clear on entry (step 6);
4. writes SPDR1 twice back to back and expects WCOL1, then clears SPIF1 and
   WCOL1 by reading SPSR1 and SPDR1 (step 7).

It prints `SPI1_OK` on USART1, or `SPI1_FAILn` with the failed step. Every
other vector slot, SPI0's included, prints `X` and stops.

Rebuild the checked-in ELF and run the integration tests (the second test is
the control: the converter on `spi` makes step 1 fail):

```bash
examples/atmega328pb-spi1/ci/build.sh
cargo test -p labwired-core --test avr spi1
```

Not modelled: slave mode (no external master clocks SPDR1), the SCK1 idle
level and sampling edge of the four SPI modes (the device models are
byte-level), and the SCK1/MOSI1/MISO1 pad levels. SPI0 on the 328P-class
cores stays the untimed model. This is a simulator result, not a
physical-board or silicon capture.
