# WCH CH32V307V-EVT-R1

## Demand position

WCH is the Tier C vendor bet in the demand-ordered onboarding list. The list
does not assign a separate survey rank to this board or to the CH32V307.
This adds a board profile to the existing CH32V307VCT6 part model.

## Board profile

The system descriptor is
[configs/systems/ch32v307v-evt-r1.yaml](../../configs/systems/ch32v307v-evt-r1.yaml).
It maps the two user LEDs to GPIOD: LED1 to PD0 and LED2 to PD1. Both LEDs
are active low. WCH's manual identifies the LED header J3; Zephyr's board
page says the LEDs are not wired to the MCU on the board and maps J3
LED1/LED2 to PD0/PD1 on J4. Both LEDs need jumper wires.

The live buyability record is in
[vendor-status.md](../../examples/ch32v307vct6/evidence/vendor-status.md).
LCSC's listing showed stock; WCH does not state a formal lifecycle status for
this board, so the receipt is buyability evidence rather than an "Active"
lifecycle designation.

The system profile adds the LEDs to the existing chip descriptor, which
models the QingKe V4F core, F1-layout RCC and GPIO, USART1 TX, the QingKe
SysTick, and a narrow WCH debug-printf channel. The board smoke asserts only
the PD0 GPIO edges. Its scoreboard counts 11 declared chip windows and 0
known zero-answering stubs.

The board's WCH-LinkE MCU, Ethernet, USB and button behavior are not modelled.
The chip's debug-printf channel is a narrow interface and does not model the
WCH-LinkE MCU.

## Firmware smoke

The committed ch32fun firmware initializes PD0 and toggles LED1. The smoke
requires at least two PD0 edges:

```c
#include "ch32fun.h"
#include <stdint.h>

#define RCC_APB2PCENR_REG (*(volatile uint32_t *)0x40021018u)
#define GPIOD_CFGLR_REG   (*(volatile uint32_t *)0x40011400u)
#define GPIOD_BSHR_REG    (*(volatile uint32_t *)0x40011410u)
#define GPIOD_BCR_REG     (*(volatile uint32_t *)0x40011414u)

int main(void) {
    SystemInit();
    funGpioInitAll();
    RCC_APB2PCENR_REG |= 1u << 5;
    GPIOD_BSHR_REG = 1u;
    GPIOD_CFGLR_REG = (GPIOD_CFGLR_REG & ~0xFu) | 0x2u;
    for (;;) {
        GPIOD_BCR_REG = 1u;
        Delay_Ms(100);
        GPIOD_BSHR_REG = 1u;
        Delay_Ms(100);
    }
}
```

Build the fixtures and run the board smoke:

```sh
RISCV_PREFIX=~/tools/riscv64-deb/root/usr \
NEWLIB=~/tools/riscv64-deb/root/usr/lib/picolibc/riscv64-unknown-elf/include \
  ./examples/ch32v307vct6/build-ch32fun-examples.sh
./scripts/onboarding_smoke.sh \
  --target-id ch32v307v-evt-r1 \
  --system configs/systems/ch32v307v-evt-r1.yaml \
  --out-dir examples/ch32v307vct6/evidence/evt-r1-onboarding-smoke \
  --prebuilt-firmware examples/ch32v307vct6/ch32fun/evt_r1_blink.elf \
  --script examples/ch32v307vct6/evt-r1-blink-smoke.yaml
```

The smoke log and metrics are committed under
[examples/ch32v307vct6/evidence/evt-r1-onboarding-smoke/](../../examples/ch32v307vct6/evidence/evt-r1-onboarding-smoke/).
This is local simulator evidence. It is not hosted model verification or
physical hardware confirmation.
