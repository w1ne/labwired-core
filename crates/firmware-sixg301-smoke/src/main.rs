// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT
//
// SiXG301 (Series 3) smoke on the shipped descriptor. Bare registers, no HAL.
// Every address and bit comes from the Silicon Labs SiMG301 CMSIS headers
// (simplicity_sdk platform/Device/SiliconLabs/SIMG301/Include):
//   CMU_NS_BASE 0x40804000, CMU_TypeDef STATUS +0x08, LOCK +0x10, CLKEN0
//   +0x64, CMU_STATUS_LOCK bit 31, CMU_LOCK_LOCKKEY_UNLOCK 0x93F7,
//   CMU_CLKEN0_GPIO bit 26;
//   GPIO_NS_BASE 0x4083C000, GPIO_TypeDef.P[4] at +0x30 (0x30 bytes each),
//   GPIO_PORT_TypeDef MODEL +0x04, DOUT +0x10, DIN +0x14, MODE2 = bits 8..11,
//   MODE DISABLED = 0, PUSHPULL = 4, WIREDANDPULLUP = 10;
//   PER_REG_BLOCK_SET/CLR/TGL_OFFSET 0x1000/0x2000/0x3000.
// These checks exercise LabWired models. They are not hardware validation.
//
// PD02 is LED0 on the BRD1019A (Renode brd1019a.repl). The checks:
//   bit 0  before CMU_CLKEN0.GPIO is set, a MODEL write does not stick;
//   bit 1  a LOCK write other than the key sets STATUS.LOCK; LOCK reads 0;
//   bit 2  while locked, the CMU_CLKEN0 SET alias write is dropped and GPIO
//          stays unclocked;
//   bit 3  the key clears STATUS.LOCK and the SET alias then enables GPIO;
//   bit 4  MODEL takes PUSHPULL on pin 2;
//   bit 5  DOUT SET alias drives PD02 high and DIN follows;
//   bit 6  DOUT TGL alias drives it low and DIN follows;
//   bit 7  DOUT CLR alias clears it after a second SET;
//   bit 8  in DISABLED mode a set DOUT does not reach DIN;
//   bit 9  in WIREDANDPULLUP a released pin reads 1 and a driven pin reads 0;
//   bit 10 the CMU_CLKEN0 CLR alias clears the GPIO enable and GPIO is gated
//          again until the SET alias restores it.
// The model drops stores to, and reads zero from, an unclocked GPIO register
// (bits 0, 2 and 10). That unclocked-access behaviour is a model assumption,
// not measured on a SiXG301 die.
// The result is published at 0x20000000 (magic when all eleven pass) and
// 0x20000004 (the pass mask), then PD02 toggles for the edge watch.
// There is no console: the SiXG301 EUSART has no LabWired model.

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};
use cortex_m_rt::entry;
use panic_halt as _;

const CMU_STATUS: *const u32 = 0x4080_4008 as *const u32;
const CMU_LOCK: *mut u32 = 0x4080_4010 as *mut u32;
const CMU_CLKEN0: *mut u32 = 0x4080_4064 as *mut u32;
const CMU_CLKEN0_SET: *mut u32 = (0x4080_4064 + 0x1000) as *mut u32;
const CMU_CLKEN0_CLR: *mut u32 = (0x4080_4064 + 0x2000) as *mut u32;
const CMU_CLKEN0_GPIO: u32 = 1 << 26;
const CMU_STATUS_LOCK: u32 = 1 << 31;
const CMU_LOCK_UNLOCK: u32 = 0x93F7;

const GPIOD_BASE: usize = 0x4083_C000 + 0x30 + 3 * 0x30;
const GPIOD_MODEL: *mut u32 = (GPIOD_BASE + 0x04) as *mut u32;
const GPIOD_DOUT: *const u32 = (GPIOD_BASE + 0x10) as *const u32;
const GPIOD_DIN: *const u32 = (GPIOD_BASE + 0x14) as *const u32;
const GPIOD_DOUT_SET: *mut u32 = (GPIOD_BASE + 0x1010) as *mut u32;
const GPIOD_DOUT_CLR: *mut u32 = (GPIOD_BASE + 0x2010) as *mut u32;
const GPIOD_DOUT_TGL: *mut u32 = (GPIOD_BASE + 0x3010) as *mut u32;
const PIN2: u32 = 1 << 2;
const PIN2_DISABLED: u32 = 0;
const PIN2_PUSHPULL: u32 = 4 << 8;
const PIN2_WIREDANDPULLUP: u32 = 10 << 8;

const RESULT_MAGIC: *mut u32 = 0x2000_0000 as *mut u32;
const RESULT_MASK: *mut u32 = 0x2000_0004 as *mut u32;
const PASS_MAGIC: u32 = 0x5136_0301;
const ALL_CHECKS: u32 = 0x7FF;

#[inline(always)]
fn rd(p: *const u32) -> u32 {
    unsafe { read_volatile(p) }
}

#[inline(always)]
fn wr(p: *mut u32, v: u32) {
    unsafe { write_volatile(p, v) }
}

#[inline(always)]
fn gpio_enabled() -> bool {
    rd(CMU_CLKEN0) & CMU_CLKEN0_GPIO != 0
}

#[entry]
fn main() -> ! {
    wr(RESULT_MAGIC, 0);
    wr(RESULT_MASK, 0);
    let mut mask = 0u32;

    // 0. Unclocked: the MODEL store is dropped.
    wr(GPIOD_MODEL, PIN2_PUSHPULL);
    if rd(GPIOD_MODEL) == 0 {
        mask |= 1 << 0;
    }

    // 1. Engage the CMU configuration lock. The CMU itself has no gate.
    wr(CMU_LOCK, 0);
    if rd(CMU_STATUS) & CMU_STATUS_LOCK != 0 && rd(CMU_LOCK) == 0 {
        mask |= 1 << 1;
    }

    // 2. A locked CMU drops the clock enable, so GPIO is still dead.
    wr(CMU_CLKEN0_SET, CMU_CLKEN0_GPIO);
    wr(GPIOD_MODEL, PIN2_PUSHPULL);
    if !gpio_enabled() && rd(GPIOD_MODEL) == 0 {
        mask |= 1 << 2;
    }

    // 3. Unlock, then clock GPIO through the CMU SET alias.
    wr(CMU_LOCK, CMU_LOCK_UNLOCK);
    let unlocked = rd(CMU_STATUS) & CMU_STATUS_LOCK == 0;
    wr(CMU_CLKEN0_SET, CMU_CLKEN0_GPIO);
    if unlocked && gpio_enabled() {
        mask |= 1 << 3;
    }

    // 4. PD02 push-pull.
    wr(GPIOD_MODEL, PIN2_PUSHPULL);
    if rd(GPIOD_MODEL) == PIN2_PUSHPULL {
        mask |= 1 << 4;
    }

    // 5..7. DOUT aliases; DIN follows the driven level.
    wr(GPIOD_DOUT_SET, PIN2);
    if rd(GPIOD_DOUT) & PIN2 != 0 && rd(GPIOD_DIN) & PIN2 != 0 {
        mask |= 1 << 5;
    }
    wr(GPIOD_DOUT_TGL, PIN2);
    if rd(GPIOD_DOUT) & PIN2 == 0 && rd(GPIOD_DIN) & PIN2 == 0 {
        mask |= 1 << 6;
    }
    wr(GPIOD_DOUT_SET, PIN2);
    wr(GPIOD_DOUT_CLR, PIN2);
    if rd(GPIOD_DOUT) & PIN2 == 0 && rd(GPIOD_DIN) & PIN2 == 0 {
        mask |= 1 << 7;
    }

    // 8. DISABLED: the input buffer is off, so a set DOUT does not reach DIN.
    wr(GPIOD_MODEL, PIN2_DISABLED);
    wr(GPIOD_DOUT_SET, PIN2);
    if rd(GPIOD_DOUT) & PIN2 != 0 && rd(GPIOD_DIN) & PIN2 == 0 {
        mask |= 1 << 8;
    }

    // 9. WIREDANDPULLUP: DOUT=1 releases the pin onto the pull-up; DOUT=0
    // drives it low.
    wr(GPIOD_MODEL, PIN2_WIREDANDPULLUP);
    let released_high = rd(GPIOD_DIN) & PIN2 != 0;
    wr(GPIOD_DOUT_CLR, PIN2);
    if released_high && rd(GPIOD_DIN) & PIN2 == 0 {
        mask |= 1 << 9;
    }

    // 10. The CLR alias removes the GPIO clock; the SET alias restores it.
    wr(CMU_CLKEN0_CLR, CMU_CLKEN0_GPIO);
    let gated = !gpio_enabled() && rd(GPIOD_MODEL) == 0;
    wr(CMU_CLKEN0_SET, CMU_CLKEN0_GPIO);
    wr(GPIOD_MODEL, PIN2_PUSHPULL);
    if gated && gpio_enabled() && rd(GPIOD_MODEL) == PIN2_PUSHPULL {
        mask |= 1 << 10;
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
