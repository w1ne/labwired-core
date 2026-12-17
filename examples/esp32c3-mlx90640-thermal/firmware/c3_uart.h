/* ESP32-C3 UART0 debug console. */
#ifndef C3_UART_H
#define C3_UART_H

#include <stdint.h>

void uart_putc(char c);
void uart_puts(const char *s);
/* Print a signed integer in decimal. */
void uart_puti(int32_t v);
/* Print a fixed-point value given as value*100 (e.g. 4910 -> "49.10"). */
void uart_putfix2(int32_t v_x100);
/* Print `n` as exactly `width` hex chars (upper-case, zero-padded). */
void uart_puthex(uint32_t n, int width);

#endif /* C3_UART_H */
