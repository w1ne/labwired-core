#include <stdint.h>

/* ATmega328PB data-space addresses, DS40001906C register summary. */
#define DATA_REG(address) (*(volatile uint8_t *)(address))
#define DDRB DATA_REG(0x24)
#define PORTB DATA_REG(0x25)
#define PINE DATA_REG(0x2C)
#define DDRE DATA_REG(0x2D)
#define PORTE DATA_REG(0x2E)
#define UCSR1A DATA_REG(0xC8)
#define UCSR1B DATA_REG(0xC9)
#define UCSR1C DATA_REG(0xCA)
#define UBRR1L DATA_REG(0xCC)
#define UBRR1H DATA_REG(0xCD)
#define UDR1 DATA_REG(0xCE)
#define BIT(n) (1u << (n))

static void usart1_putc(uint8_t byte) {
    while ((UCSR1A & BIT(5)) == 0) {
    }
    UDR1 = byte;
}

/* Single-character writes: without a startup object nothing copies .data. */
static void usart1_marker(uint8_t ok) {
    usart1_putc('P');
    usart1_putc('E');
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

/* The host AVR-LibC lacks the PB startup object, so this smoke provides reset. */
__attribute__((naked, used, section(".vectors"))) void __vectors(void) {
    __asm__ __volatile__(
        "ldi r16, 0x08\n\t"
        "out 0x3e, r16\n\t" /* SPH = RAMEND[15:8] */
        "ldi r16, 0xff\n\t"
        "out 0x3d, r16\n\t" /* SPL = RAMEND[7:0] */
        "rjmp main\n\t");
}

int main(void) {
    UCSR1A = BIT(1); /* U2X1: 9600 baud at 16 MHz. */
    UBRR1H = 0;
    UBRR1L = 103;
    UCSR1C = BIT(2) | BIT(1); /* UCSZ11:0: 8 data bits. */
    UCSR1B = BIT(3);          /* TXEN1. */

    DDRB |= BIT(5);
    DDRE = BIT(0) | BIT(1); /* PE0/PE1 outputs; PE2/PE3 inputs. */
    PORTE = BIT(0);         /* PE0 high through the latch. */
    PINE = BIT(1);          /* PE1 high through the write-one toggle. */

    usart1_marker((PINE & (BIT(1) | BIT(0))) == (BIT(1) | BIT(0)));

    /* Follow the PE3 input pad on PB5. */
    for (;;) {
        if (PINE & BIT(3)) {
            PORTB |= BIT(5);
        } else {
            PORTB &= (uint8_t)~BIT(5);
        }
    }
}
