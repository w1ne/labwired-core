// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! STM32WBA52 Tier-1 fixture firmware (Cortex-M33; built thumbv7m-none-eabi,
//! matching the in-repo H563/M33 firmware convention).
//!
//! Validates the simulator's chip model peripheral-by-peripheral with RAW
//! REGISTER accesses against the peripherals wired by
//! `configs/chips/stm32wba52.yaml`, reporting one line per peripheral class
//! over LPUART1 using the TIER1 protocol:
//!
//! ```text
//! TIER1 <class> PASS
//! TIER1 <class> FAIL code=<reason>
//! TIER1 done
//! ```
//!
//! The `uart` class is implicit: receiving `TIER1 done` over the UART is
//! itself the proof of a working UART path, so no `uart` line is printed.
//!
//! Each APB-bus peripheral (timer/pwm/i2c/spi) is FIRST poked while its RCC
//! clock-enable bit is off and required to read dead/0 — proving the stm32v2
//! clock-gate is modelled — then its bit is enabled before the behavioural
//! round-trip. dma/wdt/rtc are ungated: GPDMA1EN (AHB1) and RTCAPBEN (APB7,
//! SmartRun) are not surfaced by the V2 RCC model and IWDG has no enable gate
//! on silicon, so those are pure behavioural checks. ADC4 is gated by
//! AHB4ENR.ADC4EN (RCC + 0x94, bit 5).
//!
//! Every poll is bounded by a fixed iteration count (the simulator is
//! deterministic — no wall-clock timeouts). Register offsets follow RM0493 and
//! the simulator's models: rcc.rs (`stm32v2`), gpio.rs (`stm32v2`), uart.rs
//! (`stm32v2`), timer.rs, i2c.rs (`stm32l4`), spi.rs (`stm32h5`), gpdma.rs,
//! rtc.rs, iwdg.rs, adc.rs (`stm32wba`) and nvic.rs.

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};
use cortex_m_rt::{entry, exception};
use panic_halt as _;
use tier1_fixture_common::{rd32, spin, wr32, Console};

// ── Wired peripherals (configs/chips/stm32wba52.yaml) ─────────────────────
const RCC_BASE: u32 = 0x4602_0C00; // type rcc, profile stm32v2
const GPIOA_BASE: u32 = 0x4202_0000; // type gpio, profile stm32v2
const LPUART1_BASE: u32 = 0x4600_2400; // type uart, profile stm32v2 (console)
const TIM2_BASE: u32 = 0x4000_0000; // type timer, width 32
const TIM1_BASE: u32 = 0x4001_2C00; // type timer, advanced (id tim1_pwm)
const I2C1_BASE: u32 = 0x4000_5400; // type i2c, profile stm32l4
const SPI1_BASE: u32 = 0x4001_3000; // type spi, profile stm32h5
const GPDMA1_BASE: u32 = 0x4002_0000; // type gpdma (8ch, RM0493 fixed layout)
const IWDG_BASE: u32 = 0x4000_3000; // type iwdg
const RTC_BASE: u32 = 0x4600_7800; // type rtc (stm32l4 layout, APB7)
const ADC4_BASE: u32 = 0x4602_1000; // type adc, profile stm32wba

// V2 RCC clock-enable registers (offsets the stm32v2 RCC model exposes).
const RCC_AHB2ENR: u32 = RCC_BASE + 0x8C;
const RCC_APB1ENR: u32 = RCC_BASE + 0x9C; // APB1LENR
const RCC_APB2ENR: u32 = RCC_BASE + 0xA4;
const RCC_AHB4ENR: u32 = RCC_BASE + 0x94;

// NVIC (installed for every Cortex-M chip; declared in the yaml as `nvic`).
const NVIC_ISER0: u32 = 0xE000_E100;
const NVIC_ICER0: u32 = 0xE000_E180;
const NVIC_ISPR0: u32 = 0xE000_E200;
const NVIC_ICPR0: u32 = 0xE000_E280;
/// Software-pended test IRQ. Must be < 32 (cortex-m-rt default vector table)
/// and unused by any wired peripheral (WBA52 uses 2 and 29 in that range —
/// 20 is free).
const TEST_IRQ: i16 = 20;

// LPUART1, stm32v2 layout: ISR @ 0x1C (TXE = bit 7), TDR @ 0x28.
// Read the full ISR word and bit-test TXE: a sign-bit test on a byte
// load compiles to LDRSB reg-offset, which the simulator's 16-bit
// Thumb decoder does not implement (decoder/arm.rs only matches
// even-op 0101-family encodings).
const CONSOLE: Console = Console::new(LPUART1_BASE + 0x1C, LPUART1_BASE + 0x28, 1 << 7);

// ── Checks ──────────────────────────────────────────────────────────────────

/// clock: V2 (H5-style) RCC. HSI is on+ready out of reset; HSEON (bit 16) must
/// latch HSERDY (bit 17); SW→SWS in RCC_CFGR1 @ 0x1C is gated on the source
/// being ready (WBA uses CFGR1 for the SYSCLK switch, not the G4/WB CFGR @ 0x08;
/// RM0493 SW: 00 HSI16, 10 HSE, 11 PLL1R — 01 is reserved); AHB2ENR @ 0x8C
/// round-trips GPIO port enables.
fn check_clock() -> Result<(), &'static [u8]> {
    if rd32(RCC_BASE) & (1 << 1) == 0 {
        return Err(b"clock-hsirdy");
    }
    let cr = rd32(RCC_BASE);
    wr32(RCC_BASE, cr | (1 << 16)); // HSEON
    if rd32(RCC_BASE) & (1 << 17) == 0 {
        return Err(b"clock-hserdy");
    }
    wr32(RCC_BASE, cr); // drop HSE; HSERDY must clear
    if rd32(RCC_BASE) & (1 << 17) != 0 {
        return Err(b"clock-hserdy-stuck");
    }
    // Faithful SYSCLK switch: re-enable HSE and wait HSERDY, THEN select HSE
    // (WBA SW=10). SWS follows only once the source is ready — the RCC gates it.
    // (WBA SW=01 is a reserved encoding and never switches.)
    wr32(RCC_BASE, cr | (1 << 16)); // HSEON
    while rd32(RCC_BASE) & (1 << 17) == 0 {}
    wr32(RCC_BASE + 0x1C, 0x2); // SW=10 = HSE
    if (rd32(RCC_BASE + 0x1C) >> 2) & 0x3 != 0x2 {
        return Err(b"clock-sws");
    }
    // AHB2ENR round-trip: GPIOA/B/C/H enables.
    wr32(RCC_AHB2ENR, 0x87);
    if rd32(RCC_AHB2ENR) != 0x87 {
        return Err(b"clock-enr");
    }
    Ok(())
}

/// gpio: stm32v2 port. PA5 to output via MODER, set via BSRR, observe ODR,
/// clear via BRR. (The 0x4202_xxxx window is un-shadowed for this core —
/// bit-band alias translation is gated to M3/M4, and this is an M33.)
fn check_gpio() -> Result<(), &'static [u8]> {
    let moder = rd32(GPIOA_BASE);
    wr32(GPIOA_BASE, (moder & !(0x3 << 10)) | (0x1 << 10)); // PA5 output
    wr32(GPIOA_BASE + 0x18, 1 << 5); // BSRR set
    if rd32(GPIOA_BASE + 0x14) & (1 << 5) == 0 {
        return Err(b"gpio-set");
    }
    wr32(GPIOA_BASE + 0x28, 1 << 5); // BRR clear
    if rd32(GPIOA_BASE + 0x14) & (1 << 5) != 0 {
        return Err(b"gpio-clear");
    }
    wr32(GPIOA_BASE, moder);
    Ok(())
}

/// timer: TIM2 (32-bit), clock-gated on RCC_APB1ENR1.TIM2EN (bit 0). Gated it
/// reads dead; enabled, EGR.UG latches UIF, SR write-0 clears, and CEN makes
/// the 32-bit counter advance.
fn check_timer() -> Result<(), &'static [u8]> {
    wr32(TIM2_BASE + 0x2C, 0x1234);
    if rd32(TIM2_BASE + 0x2C) != 0 {
        return Err(b"tim-gated");
    }
    wr32(RCC_APB1ENR, rd32(RCC_APB1ENR) | (1 << 0)); // TIM2EN
    wr32(TIM2_BASE + 0x28, 0); // PSC = 0
    wr32(TIM2_BASE + 0x2C, 0xFFFF_FFFF); // ARR = max (32-bit TIM2)
    if rd32(TIM2_BASE + 0x2C) != 0xFFFF_FFFF {
        return Err(b"tim-arr32");
    }
    wr32(TIM2_BASE + 0x14, 1); // EGR.UG
    if rd32(TIM2_BASE + 0x10) & 1 == 0 {
        return Err(b"tim-uif");
    }
    wr32(TIM2_BASE + 0x10, 0); // SR: rc_w0 clear
    if rd32(TIM2_BASE + 0x10) & 1 != 0 {
        return Err(b"tim-uif-clear");
    }
    wr32(TIM2_BASE, 1); // CR1.CEN
    let c1 = rd32(TIM2_BASE + 0x24);
    spin(2_000);
    let c2 = rd32(TIM2_BASE + 0x24);
    wr32(TIM2_BASE, 0); // stop
    if c2 == c1 {
        return Err(b"tim-cnt-stuck");
    }
    Ok(())
}

/// pwm: TIM1 (advanced), clock-gated on RCC_APB2ENR.TIM1EN (bit 11). A bare UG
/// latches the compare-match flags for every channel whose CCR equals the
/// reloaded CNT — including the internal channels 5/6 at SR bits 16/17. With
/// CCR1=50 and ARR=100 the running counter must raise CC1IF when it crosses 50.
fn check_pwm() -> Result<(), &'static [u8]> {
    wr32(TIM1_BASE + 0x2C, 0x100);
    if rd32(TIM1_BASE + 0x2C) != 0 {
        return Err(b"pwm-gated");
    }
    wr32(RCC_APB2ENR, rd32(RCC_APB2ENR) | (1 << 11)); // TIM1EN
    wr32(TIM1_BASE + 0x18, 0x0068); // CCMR1: OC1M=PWM1, OC1PE
    wr32(TIM1_BASE + 0x20, 0x0001); // CCER: CC1E
    wr32(TIM1_BASE + 0x28, 0); // PSC
    wr32(TIM1_BASE + 0x2C, 100); // ARR
    wr32(TIM1_BASE + 0x34, 50); // CCR1
    wr32(TIM1_BASE + 0x44, 0x8000); // BDTR.MOE
    wr32(TIM1_BASE + 0x14, 0x1); // EGR.UG
    let sr = rd32(TIM1_BASE + 0x10);
    // UIF + CC2..4IF (CCR2..4=0 match the reloaded CNT=0) + CC5IF/CC6IF.
    if sr & 0x0003_001D != 0x0003_001D {
        return Err(b"pwm-ug-latch");
    }
    if sr & 0x2 != 0 {
        return Err(b"pwm-cc1-early"); // CCR1=50 != 0: must NOT match at UG
    }
    wr32(TIM1_BASE + 0x10, 0); // clear SR
    wr32(TIM1_BASE, 0x1); // CEN
    let mut hit = false;
    for _ in 0..20_000 {
        if rd32(TIM1_BASE + 0x10) & 0x2 != 0 {
            hit = true;
            break;
        }
    }
    wr32(TIM1_BASE, 0); // CEN off
    if !hit {
        return Err(b"pwm-cc1if");
    }
    Ok(())
}

/// dma: GPDMA1 channel 0 software-request (mem-to-mem) block copy, byte width,
/// SINC+DINC. TCF latches in C0SR, BNDT drains to 0, EN auto-clears, CFCR
/// clears the flags, and the destination must match byte-exact. Ungated:
/// RM0493 puts GPDMA1EN on AHB1ENR, not surfaced by the V2 RCC model.
fn check_dma() -> Result<(), &'static [u8]> {
    const N: usize = 8;
    const C0FCR: u32 = GPDMA1_BASE + 0x5C;
    const C0SR: u32 = GPDMA1_BASE + 0x60;
    const C0CR: u32 = GPDMA1_BASE + 0x64;
    const C0TR1: u32 = GPDMA1_BASE + 0x90;
    const C0TR2: u32 = GPDMA1_BASE + 0x94;
    const C0BR1: u32 = GPDMA1_BASE + 0x98;
    const C0SAR: u32 = GPDMA1_BASE + 0x9C;
    const C0DAR: u32 = GPDMA1_BASE + 0xA0;

    let src: [u8; N] = [0xA5, 0x5A, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    let mut dst: [u8; N] = [0; N];

    // GPDMA1 bus clock is AHB1ENR.GPDMA1EN (bit 0); set it for silicon fidelity
    // even though the model leaves the block ungated.
    wr32(RCC_BASE + 0x88, rd32(RCC_BASE + 0x88) | 0x1);

    if rd32(C0SR) & 0x1 == 0 {
        return Err(b"dma-idlef-reset");
    }
    wr32(C0FCR, 0xFFFF_FFFF); // clear any stale flags
    wr32(C0TR1, (1 << 3) | (1 << 19)); // SINC | DINC, byte width
    wr32(C0TR2, 1 << 9); // SWREQ: software request = mem-to-mem
    wr32(C0BR1, N as u32); // BNDT
    wr32(C0SAR, src.as_ptr() as u32);
    wr32(C0DAR, dst.as_mut_ptr() as u32);
    wr32(C0CR, 0x1); // EN

    let mut done = false;
    for _ in 0..20_000 {
        if rd32(C0SR) & (1 << 8) != 0 {
            // TCF
            done = true;
            break;
        }
    }
    if !done {
        wr32(C0CR, 0x2); // RESET the channel before bailing
        return Err(b"dma-tcf-timeout");
    }
    if rd32(C0BR1) & 0xFFFF != 0 {
        return Err(b"dma-bndt");
    }
    if rd32(C0CR) & 0x1 != 0 {
        return Err(b"dma-en-stuck"); // EN auto-clears at TC
    }
    wr32(C0FCR, 0xFFFF_FFFF);
    if rd32(C0SR) != 0x1 {
        return Err(b"dma-fcr");
    }
    for i in 0..N {
        if unsafe { read_volatile(dst.as_ptr().add(i)) } != src[i] {
            return Err(b"dma-data-mismatch");
        }
    }
    Ok(())
}

/// Hit counter for the software-pended test IRQ.
static mut IRQ_HITS: u32 = 0;

/// irq: NVIC delivery round-trip. Enable TEST_IRQ in ISER0, software-pend it
/// via ISPR0, and require the vector to actually run.
fn check_irq() -> Result<(), &'static [u8]> {
    wr32(NVIC_ISER0, 1 << TEST_IRQ as u32);
    wr32(NVIC_ISPR0, 1 << TEST_IRQ as u32);
    for _ in 0..10_000 {
        if unsafe { read_volatile(core::ptr::addr_of!(IRQ_HITS)) } != 0 {
            return Ok(());
        }
    }
    wr32(NVIC_ICER0, 1 << TEST_IRQ as u32);
    wr32(NVIC_ICPR0, 1 << TEST_IRQ as u32);
    Err(b"irq-not-delivered")
}

/// i2c: I2C1 (modern v2), clock-gated on RCC_APB1ENR1.I2C1EN (bit 21). Gated
/// ISR reads 0; enabled, ISR resets with TXE; PE round-trips; CR2.START latches
/// ISR.BUSY; CR2.STOP clears it.
fn check_i2c() -> Result<(), &'static [u8]> {
    if rd32(I2C1_BASE + 0x18) != 0 {
        return Err(b"i2c-gated");
    }
    wr32(RCC_APB1ENR, rd32(RCC_APB1ENR) | (1 << 21)); // I2C1EN
    if rd32(I2C1_BASE + 0x18) & 0x1 == 0 {
        return Err(b"i2c-txe-reset");
    }
    wr32(I2C1_BASE + 0x00, 1); // CR1.PE
    if rd32(I2C1_BASE + 0x00) & 0x1 == 0 {
        return Err(b"i2c-pe");
    }
    wr32(I2C1_BASE + 0x04, 1 << 13); // CR2.START → ISR.BUSY
    if rd32(I2C1_BASE + 0x18) & (1 << 15) == 0 {
        return Err(b"i2c-busy");
    }
    wr32(I2C1_BASE + 0x04, 1 << 14); // CR2.STOP → clear ISR.BUSY
    if rd32(I2C1_BASE + 0x18) & (1 << 15) != 0 {
        return Err(b"i2c-busy-stuck");
    }
    // Transaction engine: a 1-byte master write to an ABSENT slave (addr 0x52)
    // must drive the address+data phase and NACK. CR2 = SADD(0x52<<1) |
    // NBYTES(1)<<16 | AUTOEND<<25 | START<<13; the TXDR byte arms the phase.
    let cr2 = (0x52u32 << 1) | (1 << 16) | (1 << 25) | (1 << 13);
    wr32(I2C1_BASE + 0x04, cr2);
    unsafe { write_volatile((I2C1_BASE + 0x28) as *mut u8, 0xAB) }; // TXDR
    let mut nacked = false;
    for _ in 0..20_000 {
        if rd32(I2C1_BASE + 0x18) & (1 << 4) != 0 {
            nacked = true; // ISR.NACKF
            break;
        }
    }
    if !nacked {
        return Err(b"i2c-no-nack");
    }
    if rd32(I2C1_BASE + 0x18) & (1 << 15) != 0 {
        return Err(b"i2c-autoend-busy"); // AUTOEND must release the bus
    }
    wr32(I2C1_BASE + 0x1C, (1 << 4) | (1 << 5)); // ICR: NACKCF | STOPCF
    if rd32(I2C1_BASE + 0x18) & (1 << 4) != 0 {
        return Err(b"i2c-nack-stuck");
    }
    wr32(I2C1_BASE + 0x00, 0);
    Ok(())
}

/// spi: SPI1 (stm32h5 IP, new SPI register file), clock-gated on
/// RCC_APB2ENR.SPI1EN (bit 12). Gated SR reads 0; enabled, the reset pins
/// (CFG1=0x00070007, SR=TXP|TXC), the SSI-before-MASTER bring-up, the SPE
/// config lock, CTSIZE mirroring TSIZE, and a 2-frame TX run to EOT.
fn check_spi() -> Result<(), &'static [u8]> {
    if rd32(SPI1_BASE + 0x14) != 0 {
        return Err(b"spi-gated");
    }
    wr32(RCC_APB2ENR, rd32(RCC_APB2ENR) | (1 << 12)); // SPI1EN
    if rd32(SPI1_BASE + 0x08) != 0x0007_0007 {
        return Err(b"spi-cfg1-reset");
    }
    if rd32(SPI1_BASE + 0x14) != 0x0000_1002 {
        return Err(b"spi-sr-reset");
    }
    wr32(SPI1_BASE, 1 << 12); // CR1.SSI first — internal SS high
    wr32(SPI1_BASE + 0x0C, (1 << 22) | (1 << 26)); // CFG2: MASTER|SSM
    if rd32(SPI1_BASE + 0x0C) != 0x0440_0000 {
        return Err(b"spi-master");
    }
    wr32(SPI1_BASE + 0x04, 2); // CR2.TSIZE = 2
    wr32(SPI1_BASE, (1 << 12) | 1); // SPE
    let sr = rd32(SPI1_BASE + 0x14);
    if (sr >> 16) & 0xFFFF != 2 || sr & (1 << 12) != 0 {
        return Err(b"spi-ctsize");
    }
    // Config registers lock while SPE=1.
    wr32(SPI1_BASE + 0x0C, 0);
    if rd32(SPI1_BASE + 0x0C) != 0x0440_0000 {
        return Err(b"spi-spe-lock");
    }
    wr32(SPI1_BASE, (1 << 12) | (1 << 9) | 1); // CSTART
    wr32(SPI1_BASE + 0x20, 0xA5); // TXDR frame 1
    wr32(SPI1_BASE + 0x20, 0x5A); // TXDR frame 2
    let mut eot = false;
    for _ in 0..10_000 {
        if rd32(SPI1_BASE + 0x14) & (1 << 3) != 0 {
            eot = true;
            break;
        }
    }
    if !eot {
        return Err(b"spi-eot");
    }
    wr32(SPI1_BASE + 0x18, 0xFFFF_FFFF); // IFCR
    wr32(SPI1_BASE, 0); // SPE off
    wr32(SPI1_BASE + 0x0C, 0);
    wr32(SPI1_BASE + 0x04, 0);
    Ok(())
}

/// Run one ADC4 single conversion of IN1 at CFGR1.RES = `res` (bits 3:2 on
/// this block) and return DR. EOC polls are bounded.
fn adc_convert(res: u32) -> Result<u32, &'static [u8]> {
    let cfgr1 = rd32(ADC4_BASE + 0x0C) & !(0x3 << 2);
    wr32(ADC4_BASE + 0x0C, cfgr1 | (res << 2)); // CFGR1.RES
    wr32(ADC4_BASE + 0x00, (1 << 3) | (1 << 2)); // ISR rc_w1: clear EOS|EOC
    wr32(ADC4_BASE + 0x08, rd32(ADC4_BASE + 0x08) | (1 << 2)); // CR.ADSTART
    let mut n = 0u32;
    while rd32(ADC4_BASE + 0x00) & (1 << 2) == 0 {
        n += 1;
        if n > 100_000 {
            return Err(b"adc-eoc");
        }
    }
    Ok(rd32(ADC4_BASE + 0x40) & 0xFFFF)
}

/// adc: ADC4 (`stm32wba` CHSELR model, RM0493). Dead while AHB4ENR.ADC4EN is
/// off; then regulator (ADVREGEN -> LDORDY), calibration (ADCAL -> EOCAL),
/// enable (ADEN -> ADRDY) and a conversion of IN1 BY VALUE: no board drives
/// the pad, so the model converts its fixed 3.0 V source (3723 of 4095), and
/// the code must narrow to 930 when CFGR1.RES selects 10 bits. A model that
/// read RES at the G0 position [4:3] would fail the second value.
fn check_adc() -> Result<(), &'static [u8]> {
    if rd32(ADC4_BASE + 0x20) != 0 {
        return Err(b"adc-gated");
    }
    wr32(RCC_AHB4ENR, rd32(RCC_AHB4ENR) | (1 << 5)); // ADC4EN
    if rd32(ADC4_BASE + 0x20) != 0x0FFF_0000 || rd32(ADC4_BASE + 0x08) != 0 {
        return Err(b"adc-reset");
    }
    wr32(ADC4_BASE + 0x08, 1 << 28); // CR: ADVREGEN
    if rd32(ADC4_BASE + 0x00) & (1 << 12) == 0 {
        return Err(b"adc-ldordy");
    }
    wr32(ADC4_BASE + 0x08, (1 << 28) | (1 << 31)); // CR: ADCAL
    if rd32(ADC4_BASE + 0x00) & (1 << 11) == 0 {
        return Err(b"adc-eocal");
    }
    if rd32(ADC4_BASE + 0x00) & 0x1 != 0 {
        return Err(b"adc-adrdy-early");
    }
    wr32(ADC4_BASE + 0x08, (1 << 28) | 1); // CR: ADVREGEN | ADEN
    if rd32(ADC4_BASE + 0x00) & 0x1 == 0 {
        return Err(b"adc-adrdy");
    }
    wr32(ADC4_BASE + 0x28, 1 << 1); // CHSELR: IN1 (PA8)
    if adc_convert(0)? != 3723 {
        return Err(b"adc-code12");
    }
    if adc_convert(1)? != 930 {
        return Err(b"adc-code10");
    }
    Ok(())
}

/// wdt: IWDG. Ungated (clocked by the LSI on silicon — no RCC enable bit).
/// PR/RLR are write-protected until KR (0x00) gets the 0x5555 unlock and
/// re-protect on any other code; reset PR=0, RLR=0x0FFF.
fn check_wdt() -> Result<(), &'static [u8]> {
    if rd32(IWDG_BASE + 0x04) != 0 || rd32(IWDG_BASE + 0x08) != 0x0FFF {
        return Err(b"wdt-reset");
    }
    // Without the 0x5555 unlock, PR/RLR writes are dropped.
    wr32(IWDG_BASE + 0x04, 0x5);
    wr32(IWDG_BASE + 0x08, 0x123);
    if rd32(IWDG_BASE + 0x04) != 0 || rd32(IWDG_BASE + 0x08) != 0x0FFF {
        return Err(b"wdt-unprotected");
    }
    // Unlock → PR/RLR latch.
    wr32(IWDG_BASE + 0x00, 0x5555);
    wr32(IWDG_BASE + 0x04, 0x5);
    wr32(IWDG_BASE + 0x08, 0x123);
    if rd32(IWDG_BASE + 0x04) != 0x5 || rd32(IWDG_BASE + 0x08) != 0x123 {
        return Err(b"wdt-latch");
    }
    // Any other KR code (0xAAAA reload) re-protects.
    wr32(IWDG_BASE + 0x00, 0xAAAA);
    wr32(IWDG_BASE + 0x04, 0x2);
    if rd32(IWDG_BASE + 0x04) != 0x5 {
        return Err(b"wdt-reprotect");
    }
    Ok(())
}

/// rtc: RTC (stm32l4 layout). Ungated — RTCAPBEN lives on RCC_APB7ENR
/// (SmartRun domain), which the V2 RCC model does not surface. DR resets to
/// 0x2101; the WPR half-unlocks on 0xCA (readable) then unlocks on 0x53, and
/// TR round-trips under its writable mask.
fn check_rtc() -> Result<(), &'static [u8]> {
    if rd32(RTC_BASE + 0x04) != 0x0000_2101 {
        return Err(b"rtc-dr-reset");
    }
    // WPR is byte-accessed: 0xCA half-unlocks (latches, readable), 0x53 unlocks.
    unsafe { write_volatile((RTC_BASE + 0x24) as *mut u8, 0xCA) };
    if rd32(RTC_BASE + 0x24) & 0xFF != 0xCA {
        return Err(b"rtc-wpr");
    }
    unsafe { write_volatile((RTC_BASE + 0x24) as *mut u8, 0x53) };
    wr32(RTC_BASE + 0x00, 0x0012_3456); // TR
    if rd32(RTC_BASE + 0x00) != 0x0012_3456 {
        return Err(b"rtc-tr");
    }
    Ok(())
}

#[exception]
unsafe fn DefaultHandler(irqn: i16) {
    if irqn == TEST_IRQ {
        wr32(NVIC_ICER0, 1 << TEST_IRQ as u32);
        wr32(NVIC_ICPR0, 1 << TEST_IRQ as u32);
        let hits = read_volatile(core::ptr::addr_of!(IRQ_HITS));
        write_volatile(core::ptr::addr_of_mut!(IRQ_HITS), hits + 1);
    }
}

#[entry]
fn main() -> ! {
    // Console UART CR1 UE | TE: the transmitter only shifts out when both are
    // set, on silicon and in the simulated stm32v2 UART.
    wr32(LPUART1_BASE, (1 << 0) | (1 << 3));
    CONSOLE.report(b"clock", check_clock());
    CONSOLE.report(b"gpio", check_gpio());
    CONSOLE.report(b"timer", check_timer());
    CONSOLE.report(b"pwm", check_pwm());
    CONSOLE.report(b"dma", check_dma());
    CONSOLE.report(b"irq", check_irq());
    CONSOLE.report(b"i2c", check_i2c());
    CONSOLE.report(b"spi", check_spi());
    CONSOLE.report(b"adc", check_adc());
    CONSOLE.report(b"wdt", check_wdt());
    CONSOLE.report(b"rtc", check_rtc());
    CONSOLE.puts(b"TIER1 done\n");

    loop {
        spin(1_000_000);
    }
}
