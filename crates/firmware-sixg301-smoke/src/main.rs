// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT
//
// SiXG301 (Series 3) smoke on the shipped descriptor. Bare registers, no HAL.
// Every address and bit comes from the Silicon Labs SiMG301 CMSIS headers
// (simplicity_sdk platform/Device/SiliconLabs/SIMG301/Include):
//   CMU_NS_BASE 0x40804000, CMU_TypeDef.CLKEN0 at +0x64, CMU_CLKEN0_GPIO bit 26;
//   GPIO_NS_BASE 0x4083C000, GPIO_TypeDef.P[4] at +0x30 (0x30 bytes each),
//   GPIO_PORT_TypeDef MODEL +0x04, DOUT +0x10, DIN +0x14, MODE2 = bits 8..11,
//   MODE PUSHPULL = 4; PER_REG_BLOCK_SET/CLR/TGL_OFFSET 0x1000/0x2000/0x3000.
//
// PD02 is LED0 on the BRD1019A (Renode brd1019a.repl). The checks:
//   bit 0  before CMU_CLKEN0.GPIO is set, a MODEL write does not stick;
//   bit 1  CMU_CLKEN0 SET alias sets GPIO's enable bit;
//   bit 2  MODEL takes PUSHPULL on pin 2;
//   bit 3  DOUT SET alias drives PD02 high and DIN follows;
//   bit 4  DOUT TGL alias drives it low and DIN follows;
//   bit 5  DOUT CLR alias clears it after a second SET;
//   bit 6  CMU IPVERSION reads 8 (_CMU_IPVERSION_RESETVALUE, simg301_cmu.h);
//   bit 7  GPIO IPVERSION reads 8 (_GPIO_IPVERSION_RESETVALUE, simg301_gpio.h).
// The Series-2 MG26 value of both is 7, MG24's is 3.
// The result is published at 0x20000000 (magic when all eight pass) and
// 0x20000004 (the pass mask), then PD02 toggles for the edge watch.
// There is no console: the SiXG301 EUSART has no LabWired model.

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};
use cortex_m_rt::entry;
use panic_halt as _;

const CMU_IPVERSION: *const u32 = 0x4080_4000 as *const u32;
const CMU_CLKEN0: *mut u32 = 0x4080_4064 as *mut u32;
const CMU_CLKEN0_SET: *mut u32 = (0x4080_4064 + 0x1000) as *mut u32;
const CMU_CLKEN0_GPIO: u32 = 1 << 26;

const GPIO_IPVERSION: *const u32 = 0x4083_C000 as *const u32;
const SIMG301_IPVERSION: u32 = 8;
const GPIOD_BASE: usize = 0x4083_C000 + 0x30 + 3 * 0x30;
const GPIOD_MODEL: *mut u32 = (GPIOD_BASE + 0x04) as *mut u32;
const GPIOD_DOUT: *const u32 = (GPIOD_BASE + 0x10) as *const u32;
const GPIOD_DIN: *const u32 = (GPIOD_BASE + 0x14) as *const u32;
const GPIOD_DOUT_SET: *mut u32 = (GPIOD_BASE + 0x1010) as *mut u32;
const GPIOD_DOUT_CLR: *mut u32 = (GPIOD_BASE + 0x2010) as *mut u32;
const GPIOD_DOUT_TGL: *mut u32 = (GPIOD_BASE + 0x3010) as *mut u32;
const PIN2: u32 = 1 << 2;
const PIN2_PUSHPULL: u32 = 4 << 8;

const RESULT_MAGIC: *mut u32 = 0x2000_0000 as *mut u32;
const RESULT_MASK: *mut u32 = 0x2000_0004 as *mut u32;
const PASS_MAGIC: u32 = 0x5136_0301;
const ALL_CHECKS: u32 = 0xFF;

#[inline(always)]
fn rd(p: *const u32) -> u32 {
    unsafe { read_volatile(p) }
}

#[inline(always)]
fn wr(p: *mut u32, v: u32) {
    unsafe { write_volatile(p, v) }
}

#[entry]
fn main() -> ! {
    wr(RESULT_MAGIC, 0);
    wr(RESULT_MASK, 0);
    let mut mask = 0u32;

    // 0. Unclocked: the store is dropped, MODEL reads its reset value 0.
    wr(GPIOD_MODEL, PIN2_PUSHPULL);
    if rd(GPIOD_MODEL) == 0 {
        mask |= 1 << 0;
    }

    // 1. Clock GPIO through the CMU SET alias.
    wr(CMU_CLKEN0_SET, CMU_CLKEN0_GPIO);
    if rd(CMU_CLKEN0) & CMU_CLKEN0_GPIO != 0 {
        mask |= 1 << 1;
    }

    // 2. PD02 push-pull.
    wr(GPIOD_MODEL, PIN2_PUSHPULL);
    if rd(GPIOD_MODEL) == PIN2_PUSHPULL {
        mask |= 1 << 2;
    }

    // 3..5. DOUT aliases; DIN follows the driven level.
    wr(GPIOD_DOUT_SET, PIN2);
    if rd(GPIOD_DOUT) & PIN2 != 0 && rd(GPIOD_DIN) & PIN2 != 0 {
        mask |= 1 << 3;
    }
    wr(GPIOD_DOUT_TGL, PIN2);
    if rd(GPIOD_DOUT) & PIN2 == 0 && rd(GPIOD_DIN) & PIN2 == 0 {
        mask |= 1 << 4;
    }
    wr(GPIOD_DOUT_SET, PIN2);
    wr(GPIOD_DOUT_CLR, PIN2);
    if rd(GPIOD_DOUT) & PIN2 == 0 && rd(GPIOD_DIN) & PIN2 == 0 {
        mask |= 1 << 5;
    }

    // 6..7. Block versions. GPIO is clocked by now; the CMU is never gated.
    if rd(CMU_IPVERSION) == SIMG301_IPVERSION {
        mask |= 1 << 6;
    }
    if rd(GPIO_IPVERSION) == SIMG301_IPVERSION {
        mask |= 1 << 7;
    }

    wr(RESULT_MASK, mask);
    if mask == ALL_CHECKS {
        wr(RESULT_MAGIC, PASS_MAGIC);
    }

    loop {
        wr(GPIOD_DOUT_TGL, PIN2);
        for _ in 0..1_000 {
            nop();
        }
    }
}

#[inline(always)]
fn nop() {
    unsafe { core::arch::asm!("nop") };
}
