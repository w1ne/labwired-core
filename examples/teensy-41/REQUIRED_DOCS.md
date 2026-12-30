# Teensy 4.1 references

- [PJRC board specifications](https://www.pjrc.com/store/teensy41.html) identify the MIMXRT1062, 8 MB flash and pin 13 LED.
- [PJRC hardware serial](https://www.pjrc.com/teensy/td_uart.html) distinguishes Serial1 on pins 0/1 from USB Serial.
- The Teensy core maps [Serial1 to LPUART6](https://github.com/PaulStoffregen/cores/blob/master/teensy4/HardwareSerial1.cpp) and [D13 to GPIO7 bit 3](https://github.com/PaulStoffregen/cores/blob/master/teensy4/core_pins.h).
- [imxrt.h](https://github.com/PaulStoffregen/cores/blob/master/teensy4/imxrt.h) defines LPUART6 at `0x40198000` and STAT, CTRL and DATA at offsets `0x14`, `0x18` and `0x1c`.
- [NXP IMXRT1060RM](https://www.nxp.com/docs/en/reference-manual/IMXRT1060RM.pdf) covers the boot IVT, GPIO and LPUART.
