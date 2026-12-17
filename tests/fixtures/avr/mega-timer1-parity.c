// SPDX-License-Identifier: MIT
// Build with scripts/build_mega_parity.sh. The host drives INTn and
// one pin-change input together after receiving 'R', then sends a byte.
#include <avr/interrupt.h>
#include <avr/io.h>

static volatile uint8_t edge, port, channel, data, ticks, sent;

#if defined(__AVR_ATmega644P__)
ISR(INT2_vect) { edge = 1; }
ISR(PCINT2_vect) { port = 'C'; }
ISR(PCINT3_vect) { port = 'D'; }
ISR(USART0_RX_vect) { data = UDR0; channel = '0'; }
ISR(USART1_RX_vect) { data = UDR1; channel = '1'; }
ISR(USART1_UDRE_vect) {
    UCSR1B &= ~_BV(UDRIE1);
    UDR1 = data;
}
ISR(USART1_TX_vect) { sent = 1; }
#elif defined(__AVR_ATmega168__)
ISR(INT0_vect) { edge = 1; }
ISR(PCINT1_vect) { port = 'C'; }
ISR(PCINT2_vect) { port = 'D'; }
ISR(USART_RX_vect) { data = UDR0; channel = '0'; }
ISR(USART_UDRE_vect) {
    UCSR0B &= ~_BV(UDRIE0);
    UDR0 = data;
}
ISR(USART_TX_vect) {
    UCSR0B &= ~_BV(TXCIE0);
    sent = 1;
}
#else
#error Requires the ATmega644P or ATmega168 device header and startup code
#endif

ISR(TIMER1_COMPA_vect) {
    PINB = _BV(PB1);
    if (++ticks == 3) TCCR1B = 0;
}

static void report(uint8_t byte) {
    while (!(UCSR0A & _BV(UDRE0))) {}
    UDR0 = byte;
}

ISR(BADISR_vect) {
    report('!');
    for (;;) {}
}

int main(void) {
    DDRB = _BV(PB1);
    DDRD = _BV(PD4);
    UBRR0 = 3;
    UCSR0B = _BV(TXEN0) | _BV(RXEN0) | _BV(RXCIE0);
#if defined(__AVR_ATmega644P__)
    UBRR1 = 7;
    UCSR1B = _BV(TXEN1) | _BV(RXEN1) | _BV(RXCIE1);
    EICRA = _BV(ISC21) | _BV(ISC20); // rising PB2
    EIMSK = _BV(INT2);
    PCMSK2 = _BV(PCINT21); // PC5
    PCMSK3 = _BV(PCINT31); // PD7
    PCICR = _BV(PCIE2) | _BV(PCIE3);
#else
    EICRA = _BV(ISC01) | _BV(ISC00); // rising PD2
    EIMSK = _BV(INT0);
    PCMSK1 = _BV(PCINT13); // PC5
    PCMSK2 = _BV(PCINT23); // PD7
    PCICR = _BV(PCIE1) | _BV(PCIE2);
#endif
    sei();
    report('R');
    while (!edge || !port || !channel) {}

    OCR1A = 399;
    TIMSK1 = _BV(OCIE1A);
    TCCR1B = _BV(WGM12) | _BV(CS11); // CTC, (399 + 1) * 8 clocks
    while (ticks != 3) {}

    // Always report the observed wrong route. A hung ISR cannot pass.
#if defined(__AVR_ATmega644P__)
    if (port != 'D') report(port);
    else if (channel != '1') report(channel);
    else {
        UCSR1B |= _BV(UDRIE1) | _BV(TXCIE1);
#else
    if (port != 'C') report(port);
    else {
        UCSR0A = _BV(TXC0); // discard TXC from 'R' before enabling TXCIE
        UCSR0B |= _BV(UDRIE0) | _BV(TXCIE0);
#endif
        while (!sent) {}
        PORTD = _BV(PD4);
        report('K');
    }
    for (;;) {}
}
