// SPDX-License-Identifier: MIT
// Build with scripts/build_mega_parity.sh. Send the actual SPI response,
// TWI status and sensor data over USART0, including on the negative runs.
#include <avr/io.h>
#include <util/twi.h>

#if defined(__AVR_ATmega644P__)
#define SS_BIT PB4
#define MOSI_BIT PB5
#define SCK_BIT PB7
#elif defined(__AVR_ATmega168__)
#define SS_BIT PB2
#define MOSI_BIT PB3
#define SCK_BIT PB5
#else
#error Requires the ATmega644P or ATmega168 device header and startup code
#endif

static uint8_t exchange(uint8_t byte) {
    SPDR = byte;
    while (!(SPSR & _BV(SPIF))) {}
    return SPDR;
}

static uint8_t card_idle(void) {
    // The control run moves CS to PB0, held high throughout.
    PORTB = _BV(PB0) | _BV(SS_BIT);
    DDRB = _BV(PB0) | _BV(SS_BIT) | _BV(MOSI_BIT) | _BV(SCK_BIT);
    SPCR = _BV(SPE) | _BV(MSTR) | _BV(SPR1); // 250 kHz
    for (uint8_t i = 0; i < 10; ++i) exchange(0xff);
    PORTB &= ~_BV(SS_BIT);
    exchange(0x40); // CMD0
    for (uint8_t i = 0; i < 4; ++i) exchange(0);
    exchange(0x95);
    uint8_t response = 0xff;
    for (uint8_t i = 0; i < 8 && (response & 0x80); ++i) response = exchange(0xff);
    PORTB |= _BV(SS_BIT);
    return response;
}

static uint8_t twi(uint8_t flags) {
    TWCR = _BV(TWINT) | _BV(TWEN) | flags;
    while (!(TWCR & _BV(TWINT))) {}
    return TW_STATUS;
}

static uint8_t sensor_id(uint8_t *id) {
    TWBR = 72; // 100 kHz
    uint8_t status = twi(_BV(TWSTA));
    if (status != TW_START) return status;
    TWDR = 0x76 << 1;
    if ((status = twi(0)) != TW_MT_SLA_ACK) return status;
    TWDR = 0xd0;
    if ((status = twi(0)) != TW_MT_DATA_ACK) return status;
    if ((status = twi(_BV(TWSTA))) != TW_REP_START) return status;
    TWDR = (0x76 << 1) | TW_READ;
    if ((status = twi(0)) != TW_MR_SLA_ACK) return status;
    status = twi(0); // receive one byte, NACK
    if (status == TW_MR_DATA_NACK) *id = TWDR;
    return status;
}

static void send(uint8_t byte) {
    while (!(UCSR0A & _BV(UDRE0))) {}
    UDR0 = byte;
}

int main(void) {
    UBRR0 = 3;
    UCSR0B = _BV(TXEN0);
    send(card_idle());
    uint8_t id = 0xff;
    send(sensor_id(&id));
    TWCR = _BV(TWINT) | _BV(TWEN) | _BV(TWSTO);
    send(id);
    for (;;) {}
}
