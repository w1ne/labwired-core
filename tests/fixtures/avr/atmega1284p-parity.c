// SPDX-License-Identifier: MIT
// Build both images with scripts/build_atmega1284p_parity.sh.
#include <avr/interrupt.h>
#include <avr/io.h>

#ifndef __AVR_ATmega1284P__
#error This fixture requires the ATmega1284P header, CRT and vector table.
#endif

static volatile uint8_t int2_seen, port_seen, ticks, rx_port, data, sent;

ISR(INT2_vect) { int2_seen = 1; }
ISR(PCINT2_vect) { port_seen = 'C'; }
ISR(PCINT3_vect) { port_seen = 'D'; }

ISR(TIMER3_COMPA_vect) {
    PINB = _BV(PB1);
    if (++ticks == 3) TCCR3B = 0;
}

ISR(USART0_RX_vect) {
    data = UDR0;
    rx_port = '0';
}

ISR(USART1_RX_vect) {
    data = UDR1;
    rx_port = '1';
}

ISR(USART1_UDRE_vect) {
    UCSR1B &= ~_BV(UDRIE1);
    UDR1 = data;
}

ISR(USART1_TX_vect) { sent = 1; }

static void report(uint8_t c) {
    while (!(UCSR0A & _BV(UDRE0))) {}
    UDR0 = c;
}

ISR(BADISR_vect) {
    report('!');
    for (;;) {}
}

int main(void) {
    UBRR0 = 3;
    UBRR1 = 7;
    UCSR0B = _BV(TXEN0) | _BV(RXEN0) | _BV(RXCIE0);
    UCSR1B = _BV(TXEN1) | _BV(RXEN1) | _BV(RXCIE1) | _BV(TXCIE1);

    DDRA = _BV(PA0);
    DDRB = _BV(PB1) | _BV(PB2);
    DDRC = _BV(PC7);
    DDRD = _BV(PD7);
    EICRA = _BV(ISC21) | _BV(ISC20);
    EIMSK = _BV(INT2);
    PCMSK2 = _BV(PCINT23);
    PCMSK3 = _BV(PCINT31);
    PCICR = _BV(PCIE2) | _BV(PCIE3);
    PORTB = _BV(PB2);
#ifdef WRONG_PORT
    PINC = _BV(PC7);
#else
    PIND = _BV(PD7);
#endif

    // CTC, one compare every (399 + 1) * 8 = 3200 CPU clocks.
    OCR3A = 399;
    TIMSK3 = _BV(OCIE3A);
    TCCR3B = _BV(WGM32) | _BV(CS31);
    sei();
    report('R');
    while (!int2_seen || !port_seen || ticks != 3 || !rx_port) {}

    // Report the observed error on USART0 so a stalled CPU cannot pass
    // either negative control. Only a PD7 edge and USART1 can produce an echo.
    if (port_seen != 'D') {
        report(port_seen);
    } else if (rx_port != '1') {
        report(rx_port);
    } else {
        UCSR1B |= _BV(UDRIE1);
        while (!sent) {}
        PORTA = _BV(PA0);
        report('K');
    }
    for (;;) {}
}
