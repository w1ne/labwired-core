# External Components — STM32F4-Discovery

The test adds two virtual fixtures to the board headers.

| Fixture | Connection | Expected result |
| --- | --- | --- |
| MAX31855 | SPI1, chip select PA4 | Frame `0x01901600` and interrupt checks |
| Potentiometer at 25% | PA1, ADC1 channel 1 | ADC code `0x03FF` |

The script also sends `RS` to USART2 (`uart2`) for the receive-enable test.
The board manifest maps four user LEDs and the USER button. The smoke
does not use the onboard accelerometer, audio DAC, microphone or ST-LINK.
