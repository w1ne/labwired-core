#include <stdint.h>

/* ATmega328PB data-space addresses, DS40001906C register summary. */
#define DATA_REG(address) (*(volatile uint8_t *)(address))
#define DDRB DATA_REG(0x24)
#define PORTB DATA_REG(0x25)
#define TIFR3 DATA_REG(0x38)
#define TIFR4 DATA_REG(0x39)
#define TIMSK3 DATA_REG(0x71)
#define TIMSK4 DATA_REG(0x72)
#define TCCR3A DATA_REG(0x90)
#define TCCR3B DATA_REG(0x91)
#define OCR3AL DATA_REG(0x98)
#define OCR3AH DATA_REG(0x99)
#define TCCR4A DATA_REG(0xA0)
#define TCCR4B DATA_REG(0xA1)
#define UCSR1A DATA_REG(0xC8)
#define UCSR1B DATA_REG(0xC9)
#define UCSR1C DATA_REG(0xCA)
#define UBRR1L DATA_REG(0xCC)
#define UBRR1H DATA_REG(0xCD)
#define UDR1 DATA_REG(0xCE)
#define BIT(n) (1u << (n))

/* Without a startup object nothing clears .bss; main() zeroes these. */
volatile uint8_t t3_compa;
volatile uint8_t t4_ovf;

static void usart1_putc(uint8_t byte) {
    while ((UCSR1A & BIT(5)) == 0) {
    }
    UDR1 = byte;
}

/* Single-character writes: without a startup object nothing copies .data. */
static void usart1_marker(uint8_t ok) {
    usart1_putc('T');
    usart1_putc('3');
    usart1_putc('4');
    usart1_putc('_');
    if (ok) {
        usart1_putc('O');
        usart1_putc('K');
    } else {
        usart1_putc('F');
        usart1_putc('A');
        usart1_putc('I');
        usart1_putc('L');
    }
    usart1_putc('\n');
}

void reset(void) __attribute__((naked, used));
void __vector_default(void) __attribute__((signal, used));
void __vector_33(void) __attribute__((signal, used));
void __vector_44(void) __attribute__((signal, used));

/*
 * The host AVR-LibC lacks the PB startup object, so this smoke provides the
 * Table 15-1 vector table: 45 JMP slots. Slot 34 is TIMER3_COMPA and slot 45
 * is TIMER4_OVF; every other slot reports a stray vector.
 */
__attribute__((naked, used, section(".vectors"))) void __vectors(void) {
    __asm__ __volatile__(
        "jmp reset\n\t"
        ".rept 32\n\t"
        "jmp __vector_default\n\t"
        ".endr\n\t"
        "jmp __vector_33\n\t" /* slot 34: TIMER3_COMPA */
        ".rept 10\n\t"
        "jmp __vector_default\n\t"
        ".endr\n\t"
        "jmp __vector_44\n\t"); /* slot 45: TIMER4_OVF */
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

void __vector_33(void) {
    t3_compa++;
    PORTB ^= BIT(5);
}

void __vector_44(void) { t4_ovf++; }

int main(void) {
    t3_compa = 0;
    t4_ovf = 0;

    UCSR1A = BIT(1); /* U2X1: 9600 baud at 16 MHz. */
    UBRR1H = 0;
    UBRR1L = 103;
    UCSR1C = BIT(2) | BIT(1); /* UCSZ11:0: 8 data bits. */
    UCSR1B = BIT(3);          /* TXEN1. */
    DDRB |= BIT(5);

    /* Timer3: CTC, TOP = OCR3A = 249, clk/64: a compare every 1 ms. */
    OCR3AH = 0;
    OCR3AL = 249;
    TCCR3A = 0;
    TIFR3 = 0x27;
    TIMSK3 = BIT(1);               /* OCIE3A */
    TCCR3B = BIT(3) | BIT(1) | BIT(0); /* WGM32, CS31:30 = clk/64 */

    /* Timer4: normal mode, clk/1: an overflow every 65536 clocks. */
    TCCR4A = 0;
    TIFR4 = 0x27;
    TIMSK4 = BIT(0); /* TOIE4 */
    TCCR4B = BIT(0); /* CS40 */

    __asm__ __volatile__("sei");
    while (t3_compa < 20) {
    }
    __asm__ __volatile__("cli");

    /* 20 ms = 320000 clocks: 4 Timer4 overflows (at 65536 * 1..4) plus at
     * most one more while the first compare was set up. */
    usart1_marker(t4_ovf >= 4 && t4_ovf <= 5);
    for (;;) {
    }
}
