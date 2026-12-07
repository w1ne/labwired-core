# ATmega328PB TWI1 smoke

This example targets the buyable ATmega328PB-AU profile. The ATmega328PB has
two identical TWI (I²C) units. TWI1 has the TWI0 register layout at data-space
0xD8..0xDD (TWBR1, TWSR1, TWAR1, TWDR1, TWCR1, TWAMR1), SDA1 on PE0, SCL1 on
PE1, and raises `TWI1_vect`, vector 41 at word 0x0050
([DS40001906C](https://ww1.microchip.com/downloads/aemDocuments/documents/MCU08/ProductDocuments/DataSheets/40001906C.pdf)
§26, Table 15-1, register summary). A kit wired to the chip's `i2c1`
controller attaches to TWI1; `i2c` stays on TWI0.

The firmware, with a BME280 at 0x76 on `i2c1`:

1. reads the chip-ID register 0xD0 through TWI1 (START, SLA+W, register,
   repeated START, SLA+R, one byte with NACK, STOP) and checks each
   `TW_STATUS` code and the ID 0x60;
2. sends SLA+W 0x76 on TWI0 and expects `0x20` (not acknowledged);
3. sends a START on TWI1 with TWIE1 set and expects exactly one `TWI1_vect`
   entry that reads `TW_START` (0x08).

It prints `TWI1_OK` on USART1, or `TWI1_FAILn` with the failed step. Every
other vector slot, TWI0's included, prints `X` and stops.

Rebuild the checked-in ELF and run the integration tests (the second test is
the control: the sensor on `i2c` makes step 2 fail):

```bash
examples/atmega328pb-twi1/ci/build.sh
cargo test -p labwired-core --test avr twi1
```

Not modelled: slave mode (TWAR1/TWAMR1 are stored only), arbitration, bus
timing from TWBR1/TWPS (every bus event completes at once), TWWC, and the
SDA1/SCL1 pad levels. This is a simulator result, not a physical-board or
silicon capture.
