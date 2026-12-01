# ATmega328PB port E smoke

This example targets the buyable ATmega328PB-AU profile. Port E (PE0..PE3) is
PB-only: PINE/DDRE/PORTE sit at data space 0x2C..0x2E, and bits 7:4 are
unimplemented ([DS40001906C](https://ww1.microchip.com/downloads/aemDocuments/documents/MCU08/ProductDocuments/DataSheets/40001906C.pdf)
§17.4.11-13).

The firmware makes PE0/PE1 outputs, sets PE0 through PORTE and PE1 through the
PINE write-one toggle, reads both back through PINE, and prints `PE_OK` on
USART1. It then copies the PE3 input pad to PB5 with `SBIS PINE,3`.

Rebuild the checked-in ELF and run the integration test:

```bash
examples/atmega328pb-porte/ci/build.sh
cargo test -p labwired-core --test avr avr_atmega328pb_usart1::atmega328pb_firmware_drives_and_reads_port_e
```

Not modelled: the PE0/PE1 SDA1/SCL1 (TWI1) and PE2/PE3 ADC6/ADC7 alternate
functions, PCINT24..27 pin-change interrupts on port E, and masking of the
unimplemented bits 7:4. This is a simulator result, not a physical-board or
silicon capture.
