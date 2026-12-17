# ATmega644P and ATmega168 core validation

Use `configs/systems/atmega644p.yaml` or `configs/systems/atmega168.yaml`.
Each describes a standalone chip running at an assumed 16 MHz and 5 V.
The imported `onboarding/simavr-atmega168` system uses the same ATmega168
CPU with its existing port, ADC and USART attachments. The imported
`onboarding/simavr-atmega644` system still selects the plain ATmega644.

## Device facts

The references are Microchip [DS40002071A, Table 9-1](https://ww1.microchip.com/downloads/en/DeviceDoc/ATmega164P-324P-644P-Data-Sheet-40002071A.pdf#page=68)
and [DS40002074A, Table 12-4](https://ww1.microchip.com/downloads/en/DeviceDoc/ATmega48_88_168_megaAVR-Data-Sheet-40002074.pdf#page=69).
See also sections 1–2 for pinouts and memory sizes, sections 10–14 and
13–18 respectively for interrupt and timer routing, and the register
summaries in sections 29 and 31. Both parts use two-byte return addresses.
The vector tables give word addresses. The emulator's byte PC is four
times the zero-based slot index, starting at RESET.

| Property | ATmega644P | ATmega168 |
|---|---|---|
| Flash, SRAM, EEPROM | 64 KiB, 4 KiB, 2 KiB | 16 KiB, 1 KiB, 512 bytes |
| SRAM range | `0x0100–0x10ff` | `0x0100–0x04ff` |
| Vector slots including RESET | 31 | 26 |
| INT inputs in order | PD2, PD3, PB2 | PD2, PD3 |
| Pin-change groups in order | A, B, C, D | B, C (bits 0–6), D |
| ICP1, SPI SS | PD6, PB4 | PB0, PB2 |
| OC0A/B, OC1A/B, OC2A/B | PB3/4, PD5/4, PD7/6 | PD6/5, PB1/2, PB3 and PD3 |
| USART0 RX, UDRE, TX byte PCs | `0x50, 0x54, 0x58` | `0x48, 0x4c, 0x50` |
| USART1 RX, UDRE, TX byte PCs | `0x70, 0x74, 0x78` | absent |
| Single-ended ADC inputs | PA0–7 | PC0–5, dedicated ADC6 and ADC7 on 32-lead packages |
| ADMUX bandgap, ground | `0x1e, 0x1f` | `0x0e, 0x0f` |
| Internal references for REFS = 10, 11 | 1.1 V, 2.56 V | reserved, 1.1 V |

The mux and reference selections follow Tables 20-3/4 and 24-2/3.
Neither device has Timer3. The 644P summary lists RAMPZ, but section
23.7 limits it to devices with more than 64 KiB of program memory.
The model leaves it unimplemented, consistent with avr-libc's `iom644p.h`.

## Firmware and register checks

The [fixture](../../tests/fixtures/avr/mega-timer1-parity.c) is compiled
separately with the device header, startup code and ISR symbols for each
part. After receiving `R`, the host drives INT2 (644P) or INT0 (168) and a
pin-change input together, then sends one byte. The positive tests run
twice, using `0xa5` and `0x39`. The tests check the full sequence of ISR
entry PCs and three PB1 transitions from Timer1 compare A. CTC gives
`(399 + 1) × 8 = 3200` clocks between requests. The observed ISR writes
allow two clocks of instruction-boundary jitter.

| Device | Changed pad | RX channel | USART0 output | USART1 output | PD4 |
|---|---|---|---|---|---|
| 644P | PD7 | 1 | `RK` | input byte | high |
| 644P | PC5 | 1 | `RC` | none | low |
| 644P | PD7 | 0 | `R0` | none | low |
| 168 | PC5 | 0 | `R`, input byte, `K` | absent | high |
| 168 | PD7 | 0 | `RD` | absent | low |

The [second fixture](../../tests/fixtures/avr/mega-buses.c) sends CMD0 to
the microSD model on SPI, then reads register `0xd0` of the BME280 model
using TWI with a repeated START. It sends the response, TWI status and
sensor ID over USART0. Each run changes only the simulated wiring.

| Wiring | SPI response | TWI status | Sensor ID |
|---|---|---|---|
| CS on SS, sensor at `0x76` | `0x01` | `0x58` | `0x60` |
| CS on PB0 held high | `0x00` (undriven model default) | `0x58` | `0x60` |
| Sensor at `0x77` | `0x01` | `0x20` (address NACK) | `0xff` (firmware sentinel) |

The [register tests](../../crates/core/src/cpu/avr/mega_x4_x8_tests.rs)
cover interrupt priority and masks, sleep wakeup, absent registers,
counter deadlines, input capture, PWM pad selection, ADC timing and result
locking, EEPROM persistence, watchdog interrupt, SPI completion and SS
mode fault, and the level-sensitive TWI interrupt. TWINT stays asserted
across vector entry until software clears it, as specified in sections
18.9.2 and 22.9.2 and for the [1284P in 8059D, section 19.9.2](https://www.microchip.com/content/dam/mchp/documents/OTH/ProductDocuments/DataSheets/doc8059.pdf#page=233).
Synthetic pending bits check vector placement
independently of event generation. The analog tests route solved voltages
through the chip's ADC pad map and poll ADSC before reading ADCL and ADCH.

The test suite loads the checked-in ELFs. The first command optionally
rebuilds them with AVR-GCC and avr-libc.

```sh
scripts/build_mega_parity.sh
cargo test -p labwired-core --lib cpu::avr::mega_x4_x8_tests::
cargo test -p labwired-core --test avr -- avr_mega_timer1:: avr_atmega1284p::
cargo test -p labwired-core --test analog cosim_avr_atmega328p_analog::
```

## Limits of this evidence

- These are local simulation checks. There is no silicon trace, reset
  oracle, board validation or production service measurement.
- Fuse settings, clock changes, power reduction, JTAG, boot vector
  relocation and startup delays are outside the model. Firmware can use
  pads normally reserved by RESET, oscillator or JTAG configuration.
  The comparator and SPM have vector slots without event sources.
- Interrupts and pin edges are sampled at instruction boundaries. Short
  pulses can be missed. The watchdog and EEPROM use nominal timings.
  EEPROM does not interlock with flash programming.
- Timers use internal clocks and independent prescaler phases. External
  counter clocks, GTCCR synchronization and asynchronous Timer2 are
  unsupported. Selecting AS2 stops Timer2. PWM writes take effect immediately.
  The model omits forced compare, non-PWM or toggle pad drive, capture noise
  filtering and comparator capture. ICP1 latches falling edges even with
  ICIE1 clear. Firmware can write ICR1 only when it supplies TOP.
- The ADC takes an ideal sample at conversion start. AREF uses the 5 V
  supply, as does the reserved 168 reference code. Differential and gain
  inputs on the 644P read zero. Comparator triggering, ADC sleep entry
  conversion and deep-sleep clock gating are absent.
- USARTs use timed asynchronous frames with 8N1 host queues at the configured
  baud. Idle keeps the USART clock running. Deeper sleep pauses it.
  After a gap, the first observation of a queued byte starts its frame.
  There is no bit-level line, clock recovery, synchronous or USART-SPI
  mode, ninth transmit bit on the host, or multiprocessor filtering.
  SPI uses byte transfers and TWI uses immediate master transactions.
  The device checks cover CMD0 and one sensor register. They do not
  establish wire timing, SPI or TWI slave operation, arbitration,
  clock stretching or storage transfers.
