#include <stdint.h>

/* ATmega328PB data-space addresses, DS40001906C register summary. */
#define DATA_REG(address) (*(volatile uint8_t *)(address))
#define TWI0_BASE 0xB8
#define TWI1_BASE 0xD8
#define TWBR(base) DATA_REG((base) + 0)
#define TWSR(base) DATA_REG((base) + 1)
#define TWDR(base) DATA_REG((base) + 3)
#define TWCR(base) DATA_REG((base) + 4)
#define UCSR1A DATA_REG(0xC8)
#define UCSR1B DATA_REG(0xC9)
#define UCSR1C DATA_REG(0xCA)
#define UBRR1L DATA_REG(0xCC)
#define UBRR1H DATA_REG(0xCD)
#define UDR1 DATA_REG(0xCE)
#define BIT(n) (1u << (n))

/* TWCRn bits and TW_STATUS codes (DS40001906C §26.9). */
#define TWINT BIT(7)
#define TWEA BIT(6)
#define TWSTA BIT(5)
#define TWSTO BIT(4)
#define TWEN BIT(2)
#define TWIE BIT(0)

#define BME280_SLA (0x76 << 1)
#define BME280_CHIP_ID_REG 0xD0
#define BME280_CHIP_ID 0x60

/* Without a startup object nothing clears .bss; main() zeroes these. */
volatile uint8_t twi1_irq;
volatile uint8_t twi1_irq_status;

static void usart1_putc(uint8_t byte) {
    while ((UCSR1A & BIT(5)) == 0) {
    }
    UDR1 = byte;
}

/* Single-character writes: without a startup object nothing copies .data. */
static void report(uint8_t failed_step) {
    usart1_putc('T');
    usart1_putc('W');
    usart1_putc('I');
    usart1_putc('1');
    usart1_putc('_');
    if (failed_step == 0) {
        usart1_putc('O');
        usart1_putc('K');
    } else {
        usart1_putc('F');
        usart1_putc('A');
        usart1_putc('I');
        usart1_putc('L');
        usart1_putc('0' + failed_step);
    }
    usart1_putc('\n');
}

/* One master bus event: write TWCRn, wait for TWINT, return TW_STATUS. */
static uint8_t twi_step(uint8_t base, uint8_t twcr) {
    TWCR(base) = twcr;
    while ((TWCR(base) & TWINT) == 0) {
    }
    return TWSR(base) & 0xF8;
}

static void twi_stop(uint8_t base) { TWCR(base) = TWINT | TWSTO | TWEN; }

/* Read the BME280 chip-ID register through one TWI unit. Returns 0 when
 * every status code matches the master-mode tables and the ID is 0x60. */
static uint8_t read_chip_id(uint8_t base) {
    if (twi_step(base, TWINT | TWSTA | TWEN) != 0x08) { /* START */
        return 1;
    }
    TWDR(base) = BME280_SLA;
    if (twi_step(base, TWINT | TWEN) != 0x18) { /* SLA+W ACK */
        return 2;
    }
    TWDR(base) = BME280_CHIP_ID_REG;
    if (twi_step(base, TWINT | TWEN) != 0x28) { /* data ACK */
        return 3;
    }
    if (twi_step(base, TWINT | TWSTA | TWEN) != 0x10) { /* repeated START */
        return 4;
    }
    TWDR(base) = BME280_SLA | 1;
    if (twi_step(base, TWINT | TWEN) != 0x40) { /* SLA+R ACK */
        return 5;
    }
    if (twi_step(base, TWINT | TWEN) != 0x58) { /* data, NACK returned */
        return 6;
    }
    uint8_t id = TWDR(base);
    twi_stop(base);
    return id == BME280_CHIP_ID ? 0 : 7;
}

void reset(void) __attribute__((naked, used));
void __vector_default(void) __attribute__((signal, used));
void __vector_40(void) __attribute__((signal, used));

/*
 * The host AVR-LibC lacks the PB startup object, so this smoke provides the
 * Table 15-1 vector table up to slot 41 (TWI1). Every other slot, including
 * slot 25 (TWI0), reports a stray vector.
 */
__attribute__((naked, used, section(".vectors"))) void __vectors(void) {
    __asm__ __volatile__(
        "jmp reset\n\t"
        ".rept 39\n\t"
        "jmp __vector_default\n\t"
        ".endr\n\t"
        "jmp __vector_40\n\t"); /* slot 41: TWI1 */
}

void reset(void) {
    __asm__ __volatile__(
        "clr r1\n\t"
        "ldi r16, 0x08\n\t"
        "out 0x3e, r16\n\t" /* SPH = RAMEND[15:8] */
        "ldi r16, 0xff\n\t"
        "out 0x3d, r16\n\t" /* SPL = RAMEND[7:0] */
        "jmp main\n\t");
}

void __vector_default(void) {
    usart1_putc('X');
    for (;;) {
    }
}

/* TWI1: record the status and clear TWIE1. TWINT1 stays set (writing 0 to
 * it has no effect), so without this the vector would fire again. */
void __vector_40(void) {
    twi1_irq_status = TWSR(TWI1_BASE) & 0xF8;
    twi1_irq++;
    TWCR(TWI1_BASE) = TWEN;
}

static uint8_t run(void) {
    TWBR(TWI1_BASE) = 72; /* 100 kHz SCL at 16 MHz, prescaler 1. */
    TWBR(TWI0_BASE) = 72;

    /* Steps 1..7: the BME280 on TWI1 answers its chip ID. */
    uint8_t failed = read_chip_id(TWI1_BASE);
    if (failed) {
        return failed;
    }

    /* Step 8: the same address is absent on TWI0: SLA+W is not acknowledged. */
    if (twi_step(TWI0_BASE, TWINT | TWSTA | TWEN) != 0x08) {
        return 8;
    }
    TWDR(TWI0_BASE) = BME280_SLA;
    if (twi_step(TWI0_BASE, TWINT | TWEN) != 0x20) {
        return 8;
    }
    twi_stop(TWI0_BASE);

    /* Step 9: a START with TWIE1 set enters TWI1_vect once, with TW_START. */
    __asm__ __volatile__("sei");
    TWCR(TWI1_BASE) = TWINT | TWSTA | TWEN | TWIE;
    for (uint16_t spin = 0; spin < 1000 && twi1_irq == 0; spin++) {
    }
    __asm__ __volatile__("cli");
    twi_stop(TWI1_BASE);
    if (twi1_irq != 1 || twi1_irq_status != 0x08) {
        return 9;
    }
    return 0;
}

int main(void) {
    twi1_irq = 0;
    twi1_irq_status = 0;

    UCSR1A = BIT(1); /* U2X1: 9600 baud at 16 MHz. */
    UBRR1H = 0;
    UBRR1L = 103;
    UCSR1C = BIT(2) | BIT(1); /* UCSZ11:0: 8 data bits. */
    UCSR1B = BIT(3);          /* TXEN1. */

    report(run());
    for (;;) {
    }
}
