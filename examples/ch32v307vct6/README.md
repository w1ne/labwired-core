# CH32V307VCT6 (LQFP100): hardware floating point, GPIO, USART1, debug printf

Demand position: WCH is the Tier C vendor bet in the onboarding target list,
and that list names the CH32V303/307 as the downstream step after the
CH32V003 ("USB, CAN, V4F float"). The CH32V307 has no measured JetBrains
survey rank. The QingKe V4F/RV32F core foundation is already in `main`
(PR #2288). This slice adds the CH32V307VCT6 descriptor, its exercised
peripheral map, compiled firmware smokes, and a negative control on a core
without the F extension.

The CH32V307VCT6 is a WCH QingKe V4F (RV32IMAFC) microcontroller: 144 MHz
maximum, 256 KB flash, 64 KB SRAM and 80 GPIOs in LQFP100 (WCH CH32V307DS0
V3.9, Table 2-1-1). ch32fun builds it with `-march=rv32imafc -mabi=ilp32f` by
default, and its startup turns the FPU on (`mstatus.FS`), so every default
ch32fun image for this part needs the F extension.

## Copy-paste C example

```c
#include "ch32fun.h"
#include <stdint.h>
#include <string.h>

static void put_char(char c) {
    while ((USART1->STATR & USART_FLAG_TXE) == 0) {
    }
    USART1->DATAR = (uint8_t)c;
}

static void put_hex(uint32_t value) {
    for (int shift = 28; shift >= 0; shift -= 4) {
        put_char("0123456789abcdef"[(value >> shift) & 0xF]);
    }
    put_char('\r');
    put_char('\n');
}

int main(void) {
    SystemInit();
    funGpioInitAll();
    funPinMode(PA9, GPIO_CFGLR_OUT_10Mhz_AF_PP); /* USART1 TX */
    RCC->APB2PCENR |= RCC_APB2Periph_USART1;
    USART1->BRR = 0x04E2u; /* 144 MHz / 115200 */
    USART1->CTLR1 = USART_Mode_Tx | CTLR1_UE_Set;

    volatile float two = 2.0f;
    float root = __builtin_sqrtf(two); /* one fsqrt.s instruction */
    uint32_t bits;
    memcpy(&bits, &root, sizeof bits);
    put_hex(bits); /* prints 3fb504f3 */
    for (;;) {
    }
}
```

The committed fixture [`fpu_math.c`](./fpu_math.c) is the full version. It
runs a pi series, a low-pass filter, `sqrtf`, `fmaf`, overflow, a subnormal
product, division by zero, min/max, sign injection, float-to-integer and
integer-to-float conversions and comparisons in `main`. It also runs float
code in the SysTick handler (PFIC interrupt 12) while `main` is in a float
loop. It prints 23 lines of IEEE 754 bit patterns on USART1.

## Build

```sh
RISCV_PREFIX=~/tools/riscv64-deb/root/usr \
NEWLIB=~/tools/riscv64-deb/root/usr/lib/picolibc/riscv64-unknown-elf/include \
  ./examples/ch32v307vct6/build-ch32fun-examples.sh
```

The script builds three ELFs into `ch32fun/` with the compile and link lines
ch32fun.mk emits for `TARGET_MCU=CH32V307`:

| ELF | Source | What it does |
|---|---|---|
| `blink.elf` | ch32fun `examples_v30x/blink`, unmodified | PA3 toggles every `Delay_Ms(1000)` |
| `debugprintfdemo.elf` | ch32fun `examples_v30x/debugprintfdemo`, unmodified | `printf` through the WCH-LinkE debug channel, PD0 and PC0 toggle |
| `fpu_math.elf` | [`fpu_math.c`](./fpu_math.c) on the ch32fun startup | RV32F results on USART1 |

It also builds `fpu_math.c` for the host and writes the host program's output
to [`fpu_math.expected`](./fpu_math.expected). That file is the reference:
the expected values come from the host compiler and the host FPU, not from
the simulator.

## Run

```sh
cargo run -q -p labwired-cli -- test \
  --script examples/ch32v307vct6/fpu-math-smoke.yaml \
  --output-dir out/boards/ch32v307vct6/fpu-math-smoke --no-uart-stdout

cargo run -q -p labwired-cli -- test \
  --script examples/ch32v307vct6/ch32fun-debugprintf-smoke.yaml \
  --output-dir out/boards/ch32v307vct6/ch32fun-debugprintf-smoke --no-uart-stdout

cargo run -q -p labwired-cli -- test \
  --script examples/ch32v307vct6/ch32fun-blink-smoke.yaml \
  --output-dir out/boards/ch32v307vct6/ch32fun-blink-smoke --no-uart-stdout
```

`fpu-math-smoke.yaml` asserts each line of `fpu_math.expected`. The vendor
test compares the whole USART1 stream with the file and has a negative
control:

```sh
cargo test -p labwired-core --test vendor ch32v307
```

`ch32v307_fpu_firmware_stops_at_its_first_f_instruction_without_the_fpu`
runs the same ELF on the same descriptor with the core changed to QingKe V4B.
The run must fail at the first F instruction and print no result line.

The logs of the three CLI runs are in [`evidence/`](./evidence/).

## How the FPU model is checked

- The RV32F arithmetic and instruction conformance tests live in
  `crates/core/src/cpu/riscv_fpu_tests.rs` and
  `crates/core/tests/fixtures/rv32f/`; that core work landed in PR #2288.
- This part-specific smoke runs compiled `rv32imafc` firmware on the
  CH32V307VCT6 descriptor. It compares all 23 USART1 lines against the same C
  program built for the host and exercises floating-point code in both `main`
  and the SysTick handler.
- A negative control changes only the core profile to QingKe V4B. It must
  fault on the first F instruction before printing a result.
- The committed CLI logs are simulator smoke evidence. They are not a hosted
  `model_verified` verdict or a physical hardware capture.

## Scope

This descriptor lists only what a committed smoke exercises: the QingKe V4F
core, the PFIC, the 64-bit SysTick with its interrupt, the debug printf
channel, the F1-layout RCC, GPIO ports A to E and USART1 TX.

Not modelled, stated plainly:

- USART1 RX and its interrupt (PFIC 53) are wired but have no smoke on this
  part.
- USART2..UART8, SPI, I2C, timers, ADC, DAC, DMA, EXTI, AFIO remaps, CAN,
  USB FS/HS, Ethernet, SDIO, FSMC, DVP, RNG, RTC and IWDG/WWDG are absent
  from the descriptor. Firmware that touches one of them faults on the
  unmapped address.
- The flash controller is the STM32F1-layout block. It accepts ch32fun's
  startup write to `FLASH->OBR`; no V307 flash programming is smoke-tested.
- The RCC is the STM32F1 model. It does not decode the V30x `CFGR2` word or
  the V307 PLL multiplier table. `cpu_hz` (144 MHz) sets the instruction
  rate, and SysTick counts it, so the smokes above do not depend on the
  decoded PLL clock.
- The flash/SRAM split option (192+128, 224+96, 288+32 KB) is not modelled;
  the descriptor is the 256 KB + 64 KB layout.
- A NaN result is always the canonical NaN (0x7FC00000), as the RISC-V F
  extension specifies. `mstatus` has no SD bit (QingKe V4 manual, Table 8-5).
- PFIC interrupt nesting is not modelled. The hardware prologue saves the
  integer registers only; a handler saves the f registers it uses in
  software, which is also what the QingKe V4 manual (section 3.4, note 3)
  states for silicon.
- The CH32V307V-EVT-R1 now has a narrow system profile for its jumper-connected
  user LEDs. Its model scope is in
  [docs/boards/ch32v307v-evt-r1.md](../../docs/boards/ch32v307v-evt-r1.md).

## CH32V307V-EVT-R1 board profile

The board profile is
[configs/systems/ch32v307v-evt-r1.yaml](../../configs/systems/ch32v307v-evt-r1.yaml).
It maps LED1 to PD0 and LED2 to PD1. Both are active low. WCH's board manual
identifies the LED header J3. Zephyr's board page says the LEDs are not wired
to the MCU on the board and maps LED1/LED2 from J3 to PD0/PD1 on J4. The
LCSC stock receipt proves buyability, not a formal lifecycle designation.
The smoke uses LED1 on PD0.
The profile adds those LEDs to the existing chip descriptor, which models the
QingKe V4F core, F1-layout RCC and GPIO, USART1 TX, the QingKe SysTick, and a
narrow WCH debug-printf channel. The smoke asserts only PD0 GPIO edges; the
scoreboard counts 11 declared chip windows and 0 known zero-answering stubs.

The board's WCH-LinkE MCU, Ethernet, USB and button behavior are not modelled.
The chip's debug-printf channel is a narrow interface and does not model the
WCH-LinkE MCU.

Run the simulator smoke:

```sh
./scripts/onboarding_smoke.sh \
  --target-id ch32v307v-evt-r1 \
  --system configs/systems/ch32v307v-evt-r1.yaml \
  --out-dir examples/ch32v307vct6/evidence/evt-r1-onboarding-smoke \
  --prebuilt-firmware examples/ch32v307vct6/ch32fun/evt_r1_blink.elf \
  --script examples/ch32v307vct6/evt-r1-blink-smoke.yaml
```

The committed output is under
[evidence/evt-r1-onboarding-smoke/](./evidence/evt-r1-onboarding-smoke/).
The run log is
[logs/run_smoke.log](./evidence/evt-r1-onboarding-smoke/logs/run_smoke.log).
