#include <stdint.h>

/* ATmega328PB data-space addresses, DS40001906C register summary (UDR1 at
 * 0xCE as in avr-libc iom328pb.h). */
#define DATA_REG(address) (*(volatile uint8_t *)(address))
#define DDRB DATA_REG(0x24)
#define PORTB DATA_REG(0x25)
#define DDRC DATA_REG(0x27)
#define DDRE DATA_REG(0x2D)
#define PORTE DATA_REG(0x2E)
#define SPI0_BASE 0x4C
#define SPI1_BASE 0xAC
#define SPCR(base) DATA_REG((base) + 0)
#define SPSR(base) DATA_REG((base) + 1)
#define SPDR(base) DATA_REG((base) + 2)
#define UCSR1A DATA_REG(0xC8)
#define UCSR1B DATA_REG(0xC9)
#define UCSR1C DATA_REG(0xCA)
#define UBRR1L DATA_REG(0xCC)
#define UBRR1H DATA_REG(0xCD)
#define UDR1 DATA_REG(0xCE)
#define BIT(n) (1u << (n))

/* SPCRn / SPSRn bits (DS40001906C §23.5). */
#define SPIE BIT(7)
#define SPE BIT(6)
#define MSTR BIT(4)
#define SPIF BIT(7)
#define WCOL BIT(6)

/* SPI1 pads: SS1 PE2 (the MAX31855 chip select), MOSI1 PE3, SCK1 PC1. */
#define CS BIT(2)

/* Without a startup object nothing clears .bss; main() zeroes these. */
volatile uint8_t spi1_irq;
volatile uint8_t spi1_irq_spsr;
volatile uint8_t spi1_irq_data;

static void usart1_putc(uint8_t byte) {
    while ((UCSR1A & BIT(5)) == 0) {
    }
    UDR1 = byte;
}

/* Single-character writes: without a startup object nothing copies .data. */
static void report(uint8_t failed_step) {
    usart1_putc('S');
    usart1_putc('P');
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

/* One master byte: write SPDRn, wait for SPIF, read SPDRn (clears SPIF). */
static uint8_t spi_xfer(uint8_t base, uint8_t mosi) {
    SPDR(base) = mosi;
    while ((SPSR(base) & SPIF) == 0) {
    }
    return SPDR(base);
}

void reset(void) __attribute__((naked, used));
void __vector_default(void) __attribute__((signal, used));
void __vector_39(void) __attribute__((signal, used));

/*
 * The host AVR-LibC lacks the PB startup object, so this smoke provides the
 * Table 15-1 vector table up to slot 40 (SPI1_STC, word 0x004E). Every other
 * slot, including slot 18 (SPI0 STC), reports a stray vector.
 */
__attribute__((naked, used, section(".vectors"))) void __vectors(void) {
    __asm__ __volatile__(
        "jmp reset\n\t"
        ".rept 38\n\t"
        "jmp __vector_default\n\t"
        ".endr\n\t"
        "jmp __vector_39\n\t"); /* slot 40: SPI1_STC */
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

/* SPI1_STC: entry clears SPIF1, so SPSR1 reads 0 here. Clear SPIE1 too. */
void __vector_39(void) {
    spi1_irq_spsr = SPSR(SPI1_BASE);
    spi1_irq_data = SPDR(SPI1_BASE);
    spi1_irq++;
    SPCR(SPI1_BASE) = SPE | MSTR;
}

static uint8_t run(void) {
    /* MAX31855 default frame: 25 C thermocouple, 22 C internal, no fault. */

    DDRE = CS | BIT(3); /* SS1 and MOSI1 outputs. */
    PORTE = CS;
    DDRC = BIT(1);                /* SCK1 output. */
    DDRB = BIT(2) | BIT(3) | BIT(5); /* SS0, MOSI0, SCK0 outputs. */
    PORTB = BIT(2);
    SPCR(SPI1_BASE) = SPE | MSTR; /* fosc/4, mode 0, MSB first. */
    SPCR(SPI0_BASE) = SPE | MSTR;

    /* Steps 1..4: the MAX31855 on SPI1 clocks out its 32-bit frame. */
    PORTE = 0;
    for (uint8_t i = 0; i < 4; i++) {
        uint8_t expected = i == 0 ? 0x01 : i == 1 ? 0x90 : i == 2 ? 0x16 : 0x00;
        if (spi_xfer(SPI1_BASE, 0) != expected) {
            PORTE = CS;
            return 1 + i;
        }
    }
    PORTE = CS;

    /* Step 5: with the converter selected, an SPI0 byte does not clock it:
     * SPI0 reads nothing and the next SPI1 byte is still the frame's first. */
    PORTE = 0;
    uint8_t spi0 = spi_xfer(SPI0_BASE, 0);
    uint8_t first = spi_xfer(SPI1_BASE, 0);
    PORTE = CS;
    if (spi0 != 0 || first != 0x01) {
        return 5;
    }

    /* Step 6: SPIE1 set, one byte enters SPI1_STC once; entry clears SPIF1. */
    PORTE = 0;
    __asm__ __volatile__("sei");
    SPCR(SPI1_BASE) = SPIE | SPE | MSTR;
    SPDR(SPI1_BASE) = 0;
    for (uint16_t spin = 0; spin < 1000 && spi1_irq == 0; spin++) {
    }
    __asm__ __volatile__("cli");
    PORTE = CS;
    if (spi1_irq != 1 || (spi1_irq_spsr & SPIF) != 0 || spi1_irq_data != 0x01) {
        return 6;
    }

    /* Step 7: SPDR1 written during a transfer sets WCOL1; reading SPSR1 and
     * then SPDR1 clears SPIF1 and WCOL1. */
    SPDR(SPI1_BASE) = 0;
    SPDR(SPI1_BASE) = 0;
    if ((SPSR(SPI1_BASE) & WCOL) == 0) {
        return 7;
    }
    while ((SPSR(SPI1_BASE) & SPIF) == 0) {
    }
    (void)SPDR(SPI1_BASE);
    if ((SPSR(SPI1_BASE) & (SPIF | WCOL)) != 0) {
        return 7;
    }
    return 0;
}

int main(void) {
    spi1_irq = 0;
    spi1_irq_spsr = 0;
    spi1_irq_data = 0;

    UCSR1A = BIT(1); /* U2X1, UBRR1 103: 19,231 baud at 16 MHz. */
    UBRR1H = 0;
    UBRR1L = 103;
    UCSR1C = BIT(2) | BIT(1); /* UCSZ11:0: 8 data bits. */
    UCSR1B = BIT(3);          /* TXEN1. */

    report(run());
    for (;;) {
    }
}
