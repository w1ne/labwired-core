// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.
//
// ── Architectural separation ────────────────────────────────────────────────
// GPIO is one struct PER FAMILY behind the `GpioPort` enum. The STM32F1
// config registers (CRL/CRH), the STM32v2 registers (MODER/OTYPER/…/AFRH) and
// the nRF52 registers (DIR/PIN_CNF) each live ONLY in their own variant — a
// register from one family cannot exist on another. The chip-yaml `profile`
// selects the variant; the `Peripheral` impl and the `odr_offset`/`idr_offset`
// bus helpers dispatch to the active family.

use crate::pins::PinPort;
use crate::SimResult;
use std::str::FromStr;

/// A pad's electrical role, derived from the GPIO model's direction/mode
/// registers (never fabricated). `Unknown` is returned where a family's model
/// cannot decide. Serialized lowercase for the `pin_routing` wasm export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GpioMode {
    Input,
    Output,
    /// Pad handed to a peripheral (alternate function / routed via a GPIO matrix).
    Af,
    Analog,
    Unknown,
}

/// Where a GPIO port keeps its pads' output latch and input register, as
/// offsets into the port's own window. See [`crate::Peripheral::gpio_port_offsets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpioPortOffsets {
    /// The output latch (STM32 `ODR`, nRF `OUT`, AVR `PORTx`).
    pub output: u64,
    /// The input register (STM32 `IDR`, nRF `IN`, AVR `PINx`).
    pub input: u64,
}

/// One input/output register bank of a GPIO peripheral. Register bit `n`
/// represents absolute pad `first_pad + n`, for `n < pad_count`.
/// Kept on the peripheral capability so routers do not identify silicon by
/// concrete-type downcasts or by coincident register offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpioRegisterBank {
    pub first_pad: u8,
    pub pad_count: u8,
    pub input: u64,
    pub output: u64,
}

/// Routing metadata for one GPIO pad: its [`GpioMode`] plus, when the model can
/// resolve it, the peripheral signal `func` name (`"I2CEXT0_SDA"`, `"AF4"`, …).
/// `func` is `None` when the model cannot name the signal — null over a guess.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GpioRouting {
    pub mode: GpioMode,
    pub func: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GpioRegisterLayout {
    #[default]
    Stm32F1,
    /// WCH CH32V003 GPIO port. The data and set/reset registers use the F1
    /// register semantics, but this part has one 8-pin CFGLR at +0x00 and a
    /// reserved word at +0x04 (not the F1 CFGHR). This remains an explicit
    /// layout so firmware cannot read/write a fictitious high config register.
    Wch,
    Stm32V2,
    Nrf52,
    /// Nordic **nRF54L family** (nRF54L05/10/15, nRF54LM20A/B) GPIO port.
    ///
    /// The same registers as [`GpioRegisterLayout::Nrf52`] with the same
    /// meanings, at a COMPACTED set of offsets: OUT @0x000, OUTSET @0x004,
    /// OUTCLR @0x008, IN @0x00C, DIR @0x010, DIRSET @0x014, DIRCLR @0x018,
    /// LATCH @0x020, DETECTMODE @0x024, PIN_CNF[n] @0x080 + 4n. Source: Nordic
    /// MDK `nrf54lm20a_application.svd`, peripheral GLOBAL_P2.
    ///
    /// ⚠️ This is NOT a constant shift of the nRF52 map, which is why it is a
    /// layout and not a `reg_offset`. OUT..DIRCLR moved by 0x504 (DETECTMODE
    /// by 0x500), but PIN_CNF moved from 0x700 to 0x080 — a delta of 0x680. A
    /// port declared as nRF52-with-an-offset therefore serves DIR and OUT
    /// correctly and drops every PIN_CNF access on the floor, which is silent:
    /// LEDs still light, because they only need DIR and OUT, while an input's
    /// pull-up configuration — written by Zephyr and nrfx through PIN_CNF
    /// alone — never arrives. That would be a pull-configuration fidelity
    /// gap, not a dead button: the port derives an undriven input's idle level
    /// from PIN_CNF.PULL, and an externally driven input (board_io, GPIO
    /// stimulus) still reads its driven level. LATCH itself is not modelled — the nRF54L
    /// `translate` arm leaves it unmapped rather than folding it onto
    /// DETECTMODE.
    Nrf54l,
    /// NXP Kinetis (KW41Z GPIOA/B/C): PDOR @0x0 (output), PSOR/PCOR/PTOR
    /// set/clear/toggle, PDIR @0x10 (input), PDDR @0x14 (direction).
    Kinetis,
    /// Silicon Labs EFR32 Series 2 (xG21–xG29) GPIO port: the per-port
    /// GPIO_PORT_TypeDef struct — CTRL @0x00, MODEL @0x04, MODEH @0x0C,
    /// DOUT @0x10 (output), DIN @0x14 (input). Offsets from the vendor CMSIS
    /// header (simplicity_sdk `efr32mg26_gpio_port.h`).
    Efr32s2,
    /// Silicon Labs EFM32 **Series 0** (Gecko G/GG/LG/WG/TG/ZG/HG) GPIO port:
    /// GPIO_P_TypeDef — CTRL @0x00, MODEL @0x04, MODEH @0x08, DOUT @0x0C,
    /// DOUTSET/CLR/TGL @0x10/0x14/0x18, DIN @0x1C, PINLOCKN @0x20. Six ports
    /// at a 0x24 stride from 0x40006000 (Gecko SDK `efm32gg_gpio_p.h`).
    Efm32s0,
    /// Silicon Labs EFM32/EFR32 **Series 1** (JG1/PG1/JG12/PG12, xG1/xG12/xG13)
    /// GPIO port: GPIO_P_TypeDef — the Series-0 map with DOUTSET/DOUTCLR
    /// (0x10/0x14) reserved and OVTDIS @0x28 added. Six ports at a 0x30
    /// stride from 0x4000A000 (Gecko SDK `efm32pg1b_gpio_p.h`). Same port
    /// model as [`Self::Efm32s0`], different map.
    Efm32s1,
    /// Microchip **SAM** (SAM D21 / D51 / E5x) PORT group — DIR @0x00 with
    /// CLR/SET/TGL aliases, OUT @0x10 with the same three aliases, IN @0x20,
    /// CTRL @0x24, WRCONFIG @0x28, PMUX[16] @0x30, PINCFG[32] @0x40. Offsets
    /// from `ATSAMD21G18A.svd` (Microchip, Apache-2.0), cluster GROUP.
    ///
    /// One LabWired port = one PORT GROUP. The groups sit at a 0x80 stride
    /// inside a single 0x200 PORT window, so a SAM chip YAML declares each
    /// group as its own peripheral at `PORT_base + 0x80 * n` — the same
    /// per-port-window shape the EFR32 Series-2 ports use.
    SamPort,
    /// Renesas RA PORT (RA4M1 R01UH0887 §19): PCNTR1 PDR[15:0]/PODR[31:16],
    /// PCNTR2 PIDR[15:0], PCNTR3 POSR[15:0]/PORR[31:16]. One instance = 16 pins.
    RaPort,
    /// NXP i.MX RT GPIO: DR@0x00, GDIR@0x04, PSR@0x08,
    /// DR_SET@0x84, DR_CLEAR@0x88, DR_TOGGLE@0x8C (IMXRT1060RM).
    Imxrt,
    /// NXP LPC21xx/LPC22xx legacy (slow) GPIO port: IOPIN @0x0, IOSET @0x4,
    /// IODIR @0x8, IOCLR @0xC. One instance = one port; LPC2294 has four at a
    /// 0x10 stride from 0xE0028000 (RTEMS `bsps/arm/rtl22xx/include/lpc22xx.h`).
    Lpc2xxx,
    /// QuickLogic EOS S3 MISC IO: IO_INPUT @0x0, IO_OUTPUT @0x4, eight GPIOs
    /// (`MISC_CTRL` +0x100/+0x104 = 0x4000_5100; qorc-sdk `HAL/inc/eoss3_dev.h`
    /// and `HAL/src/eoss3_hal_gpio.c`, Renode `EOSS3_IntrCtrl` misc region).
    EosS3,
    /// Analog Devices (Maxim) MAX32650 GPIO: EN/OUT_EN/OUT with SET/CLR
    /// aliases, IN @0x24, IN_EN @0x30, PDPU_SEL0/1 pulls. One instance = one
    /// 32-pin port (MSDK `MAX32650/Include/gpio_regs.h`, `gpio_reva.c`).
    Max32650,
    /// Renesas (Dialog) DA14592 GPIO: P0 and P1 (16 pads each) share one
    /// block with interleaved DATA/SET/RESET words and one MODE word per pad.
    /// One instance = both ports; pad `16 * port + n` is Pport.n (Renode
    /// `RenesasDA14_GPIO`, Zephyr `gpio_smartbond.c`).
    Da14,
    /// Arm CMSDK AHB GPIO (16 pins per port) with the CAES UT32M0R500
    /// additions: SOFTRESET @0x3C, PULL_ENABLE @0x40, PULL_UP_DOWN @0x44.
    /// Pad `16 * bank + n` is GPIO number `16 * bank + n` (Renode
    /// `ARM_AHB_GPIO`, Frontgrade app note "UT32M0R500 Enable the GPIO").
    Cmsdk,
}

impl FromStr for GpioRegisterLayout {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let v = value.trim().to_ascii_lowercase();
        match v.as_str() {
            "stm32f1" | "f1" | "legacy" => Ok(Self::Stm32F1),
            "wch" | "ch32v003" => Ok(Self::Wch),
            "stm32v2" | "v2" | "modern" | "stm32-modern" | "h5" | "stm32h5" => Ok(Self::Stm32V2),
            "nrf52" | "nordic" => Ok(Self::Nrf52),
            "nrf54l" | "nrf54lm20a" | "nrf54l15" => Ok(Self::Nrf54l),
            "kinetis" | "kw41z" | "nxp" => Ok(Self::Kinetis),
            "efr32s2" | "efr32_series2" | "efr32xg2" => Ok(Self::Efr32s2),
            "efm32s0" | "efm32_series0" | "efm32gg" => Ok(Self::Efm32s0),
            "efm32s1" | "efm32_series1" => Ok(Self::Efm32s1),
            "sam" | "sam_port" | "samd" | "samd21" | "samd51" | "microchip" => Ok(Self::SamPort),
            "ra_port" | "ra4m1" | "renesas_port" => Ok(Self::RaPort),
            "imxrt" | "imxrt_gpio" => Ok(Self::Imxrt),
            "lpc2xxx" | "lpc21xx" | "lpc22xx" => Ok(Self::Lpc2xxx),
            "eos_s3" | "eoss3" | "eos_s3_misc" => Ok(Self::EosS3),
            "max32650" | "max3265x" | "mxc_gpio_me10" => Ok(Self::Max32650),
            "da14" | "da1459x" | "smartbond" => Ok(Self::Da14),
            "cmsdk" | "cmsdk_ahb" | "arm_ahb_gpio" | "ut32" => Ok(Self::Cmsdk),
            _ => Err(format!(
                "unsupported GPIO register layout '{}'; supported: stm32f1, wch, stm32v2, nrf52, nrf54l, kinetis, efr32s2, efm32s0, efm32s1, sam_port, ra_port, imxrt, lpc2xxx, eos_s3, max32650, da14, cmsdk",
                value
            )),
        }
    }
}

/// STM32 GPIOx_LCKR write: LCKK (bit 16) must be written 1-0-1 with the same
/// LCK[15:0] mask before the configuration is locked (RM0008 §9.2.7, RM0456
/// §13.4.8). LCKK reads 0 until the sequence completes. Once it reads 1, the
/// key and pin mask stay latched until reset; later writes cannot lock more
/// pins. `seq` is 0 idle, 1 after LCKK=1, 2 after LCKK=0.
fn stm32_lckr_write(lckr: &mut u32, seq: &mut u8, locked_pins: &mut u32, value: u32) {
    const LCKK: u32 = 1 << 16;
    if *lckr & LCKK != 0 {
        return;
    }
    let pins = value & 0xFFFF;
    if value & LCKK != 0 {
        if *seq == 2 && pins == *lckr {
            *locked_pins = pins;
            *seq = 0;
            *lckr = pins | LCKK;
        } else {
            // A fresh key write can start (or restart) the sequence, but it
            // cannot complete an earlier one; a changed mask also restarts.
            *seq = if *seq == 2 { 0 } else { 1 };
            *lckr = pins;
        }
    } else {
        *seq = if *seq == 1 && pins == *lckr { 2 } else { 0 };
        *lckr = pins;
    }
}

// ── STM32F1 (CRL/CRH config registers) ───────────────────────────────────────
#[derive(Debug, Default, serde::Serialize)]
pub struct F1Gpio {
    crl: u32,  // 0x00
    crh: u32,  // 0x04
    idr: u32,  // 0x08
    odr: u32,  // 0x0C
    lckr: u32, // 0x18
    /// LCKR lock sequence state: 0 idle, 1 LCKK=1 seen, 2 LCKK=0 seen.
    #[serde(default)]
    lckr_seq: u8,
    /// Pins whose CRL/CRH nibble is locked by the LCKR sequence.
    #[serde(default)]
    locked_pins: u32,
    /// Pins the outside world is holding. The input pull (CNF = 10, ODR picks
    /// the rail) applies only where this bit is clear, so a button on the pad
    /// wins over the weak resistor. Not a register: snapshots stay the
    /// register file they were.
    #[serde(skip)]
    external: u32,
}

impl F1Gpio {
    fn new() -> Self {
        // Reset value: floating input on every pin.
        Self {
            crl: 0x4444_4444,
            crh: 0x4444_4444,
            ..Default::default()
        }
    }
    /// Mask of pins configured as an output (push-pull or open-drain).
    ///
    /// CRL covers pins 0..7, CRH pins 8..15; each pin owns a nibble whose low
    /// two bits are MODE (00 = input, non-zero = output at some speed) and
    /// whose high two bits are CNF (RM0008 §9.2.1/9.2.2).
    fn output_mask(&self) -> u32 {
        let mut mask = 0u32;
        for pin in 0..16u32 {
            let cr = if pin < 8 { self.crl } else { self.crh };
            let nibble = (cr >> ((pin % 8) * 4)) & 0xF;
            if nibble & 0x3 != 0 {
                mask |= 1 << pin;
            }
        }
        mask
    }

    /// Mask of output pins in open-drain mode (CNF bit 2 set, i.e. nibble 0b01xx
    /// with MODE != 00 — RM0008 §9.2.1 table 20).
    fn open_drain_mask(&self) -> u32 {
        let mut mask = 0u32;
        for pin in 0..16u32 {
            let cr = if pin < 8 { self.crl } else { self.crh };
            let nibble = (cr >> ((pin % 8) * 4)) & 0xF;
            if nibble & 0x3 != 0 && nibble & 0x4 != 0 {
                mask |= 1 << pin;
            }
        }
        mask
    }

    /// Mask of pins in input-with-pull mode (MODE = 00, CNF = 10; RM0008
    /// §9.1.1 table 20). ODR picks the rail: 1 pull-up, 0 pull-down.
    fn pull_mask(&self) -> u32 {
        let mut mask = 0u32;
        for pin in 0..16u32 {
            let cr = if pin < 8 { self.crl } else { self.crh };
            if (cr >> ((pin % 8) * 4)) & 0xF == 0b1000 {
                mask |= 1 << pin;
            }
        }
        mask
    }

    /// IDR as silicon presents it: the *pin* level, not a separate latch.
    ///
    /// A push-pull output drives its pin, so reading IDR returns what ODR is
    /// driving. Returning a bare latch instead makes `digitalRead()` on an
    /// OUTPUT pin — one of the most common Arduino idioms — read 0 forever.
    /// Open-drain outputs only pull LOW; driving a 1 releases the pin, so the
    /// level is whatever the external world decides, which is what the
    /// latched `idr` represents here. An input with its pull on (CNF = 10)
    /// that nothing outside holds reads the pull's rail, as the pull drives
    /// the pad on silicon; an external driver wins over the weak pull.
    fn effective_idr(&self) -> u32 {
        let out = self.output_mask();
        let od = self.open_drain_mask();
        let push_pull = out & !od;
        // Open-drain pins read as driven only while ODR is 0.
        let od_driven_low = od & !self.odr;
        let driven = push_pull | od_driven_low;
        let from_pull = self.pull_mask() & !self.external;
        let from_latch = !driven & !from_pull;
        ((self.odr & push_pull) | (self.odr & from_pull) | (self.idr & from_latch)) & 0xFFFF
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.crl,
            0x04 => self.crh,
            0x08 => self.effective_idr(),
            0x0C => self.odr,
            0x18 => self.lckr,
            _ => {
                crate::census_reg!("gpio:F1Gpio", offset, "read");
                0
            }
        }
    }
    /// CRL (`high == false`) or CRH nibble mask of the locked pins.
    fn locked_config_mask(&self, high: bool) -> u32 {
        let pins = if high {
            self.locked_pins >> 8
        } else {
            self.locked_pins
        };
        (0..8)
            .filter(|pin| pins & (1 << pin) != 0)
            .fold(0, |mask, pin| mask | (0xF << (pin * 4)))
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        let merge = |old: u32, new: u32, lock: u32| (old & lock) | (new & !lock);
        match offset {
            0x00 => self.crl = merge(self.crl, value, self.locked_config_mask(false)),
            0x04 => self.crh = merge(self.crh, value, self.locked_config_mask(true)),
            0x0C => self.odr = value & 0xFFFF,
            0x10 => {
                // BSRR: low 16 set, high 16 reset; BS has priority over BR.
                let set = value & 0xFFFF;
                let reset = (value >> 16) & 0xFFFF;
                self.odr &= !reset;
                self.odr |= set;
            }
            0x14 => {
                // BRR: reset selected ODR bits.
                self.odr &= !(value & 0xFFFF);
            }
            0x18 => stm32_lckr_write(
                &mut self.lckr,
                &mut self.lckr_seq,
                &mut self.locked_pins,
                value,
            ),
            _ => {
                crate::census_reg!("gpio:F1Gpio", offset, "write");
            }
        }
    }
}

// ── STM32v2 / H5-style (MODER/OTYPER/OSPEEDR/PUPDR/AFR) ───────────────────────
#[derive(Debug, Default, serde::Serialize)]
pub struct V2Gpio {
    moder: u32,   // 0x00
    otyper: u32,  // 0x04
    ospeedr: u32, // 0x08
    pupdr: u32,   // 0x0C
    idr: u32,     // 0x10
    odr: u32,     // 0x14
    lckr: u32,    // 0x1C
    afrl: u32,    // 0x20
    afrh: u32,    // 0x24
    /// U5/U5-like HSLVR (0x2C) high-speed/low-voltage pin select.
    hslvr: u32,
    /// U5/U5-like SECCFGR (0x30) security attribution (reset 0xFFFF).
    seccfgr: u32,
    /// LCKR lock sequence state: 0 idle, 1 LCKK=1 seen, 2 LCKK=0 seen.
    #[serde(default)]
    lckr_seq: u8,
    /// Pins whose configuration is locked by the LCKR sequence.
    #[serde(default)]
    locked_pins: u32,
    /// Pins the outside world is holding. A pull applies only where this bit
    /// is clear, so a button on the pad wins over the weak resistor. Not a
    /// register: snapshots stay the register file they were.
    #[serde(skip)]
    external: u32,
}

impl V2Gpio {
    /// Mask of pins whose MODER field selects general-purpose output (0b01).
    /// Two bits per pin (RM0368 §8.4.1).
    fn output_mask(&self) -> u32 {
        let mut mask = 0u32;
        for pin in 0..16u32 {
            if (self.moder >> (pin * 2)) & 0x3 == 0b01 {
                mask |= 1 << pin;
            }
        }
        mask
    }

    /// IDR as silicon presents it: the *pin* level, not a separate latch.
    ///
    /// A push-pull output drives its pin, so reading IDR returns what ODR is
    /// driving. Returning a bare latch instead makes `digitalRead()` on an
    /// OUTPUT pin — one of the most common Arduino idioms — read 0 forever.
    /// OTYPER bit set = open-drain: the pin is only driven while ODR is 0;
    /// a 1 releases it. An undriven pin with nothing else holding it takes
    /// its level from PUPDR (01 pull-up, 10 pull-down). An external driver
    /// recorded by `set_external_input` wins over that weak pull. Analog MODER
    /// mode disables the digital input and forces the IDR bit low.
    fn effective_idr(&self) -> u32 {
        let out = self.output_mask();
        let open_drain = out & self.otyper;
        let push_pull = out & !self.otyper;
        let od_driven_low = open_drain & !self.odr;
        let driven = push_pull | od_driven_low;
        let mut analog = 0u32;
        for pin in 0..16u32 {
            if (self.moder >> (pin * 2)) & 0x3 == 0b11 {
                analog |= 1 << pin;
            }
        }
        let undriven = !driven & 0xFFFF;
        let mut pull_level = 0u32;
        let mut pull_apply = 0u32;
        for pin in 0..16u32 {
            match (self.pupdr >> (pin * 2)) & 0x3 {
                0b01 => {
                    pull_apply |= 1 << pin;
                    pull_level |= 1 << pin;
                }
                0b10 => pull_apply |= 1 << pin,
                _ => {}
            }
        }
        let from_pull = undriven & pull_apply & !self.external;
        let from_latch = undriven & !from_pull;
        ((self.odr & push_pull) | (pull_level & from_pull) | (self.idr & from_latch))
            & 0xFFFF
            & !analog
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.moder,
            0x04 => self.otyper,
            0x08 => self.ospeedr,
            0x0C => self.pupdr,
            0x10 => self.effective_idr(),
            0x14 => self.odr,
            0x1C => self.lckr | u32::from(self.locked_pins != 0) << 16,
            0x20 => self.afrl,
            0x24 => self.afrh,
            0x2C => self.hslvr,
            0x30 => self.seccfgr,
            _ => {
                crate::census_reg!("gpio:V2Gpio", offset, "read");
                0
            }
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) {
        // Expand each locked pin bit to its 2-bit MODER/OSPEEDR/PUPDR field.
        let mut locked2 = 0u32;
        let mut locked4_low = 0u32;
        let mut locked4_high = 0u32;
        for pin in 0..16 {
            if self.locked_pins & (1 << pin) != 0 {
                locked2 |= 0b11 << (pin * 2);
                if pin < 8 {
                    locked4_low |= 0xF << (pin * 4);
                } else {
                    locked4_high |= 0xF << ((pin - 8) * 4);
                }
            }
        }
        let merge = |old: u32, new: u32, lock: u32| (old & lock) | (new & !lock);
        match offset {
            0x00 => self.moder = merge(self.moder, value, locked2),
            0x04 => self.otyper = merge(self.otyper, value & 0xFFFF, self.locked_pins),
            0x08 => self.ospeedr = merge(self.ospeedr, value, locked2),
            0x0C => self.pupdr = merge(self.pupdr, value, locked2),
            0x10 => self.idr = value & 0xFFFF,
            0x14 => self.odr = value & 0xFFFF,
            0x18 => {
                // BSRR: low 16 set, high 16 reset; BS has priority over BR.
                let set = value & 0xFFFF;
                let reset = (value >> 16) & 0xFFFF;
                self.odr &= !reset;
                self.odr |= set;
            }
            0x1C => stm32_lckr_write(
                &mut self.lckr,
                &mut self.lckr_seq,
                &mut self.locked_pins,
                value,
            ),
            0x20 => self.afrl = merge(self.afrl, value, locked4_low),
            0x24 => self.afrh = merge(self.afrh, value, locked4_high),
            0x2C => self.hslvr = merge(self.hslvr, value, self.locked_pins),
            0x30 => self.seccfgr = merge(self.seccfgr, value & 0xFFFF, self.locked_pins),
            0x28 => {
                // BRR: reset selected ODR bits.
                self.odr &= !(value & 0xFFFF);
            }
            _ => {
                crate::census_reg!("gpio:V2Gpio", offset, "write");
            }
        }
    }
}

/// Engine-internal per-pin IN latch on an nRF52 GPIO port (see the arm in
/// `Nrf52Gpio::write_reg`). Inside the port's window, in space the silicon
/// reserves, so a store here still services the bus's GPIO edge hooks.
pub(crate) const NRF52_GPIO_PAD_LATCH: u64 = 0x7F0;

// ── nRF52 (DIR / OUT / IN / PIN_CNF) ──────────────────────────────────────────
#[derive(Debug, serde::Serialize)]
pub struct Nrf52Gpio {
    odr: u32,        // OUT        0x504
    idr: u32,        // IN         0x510 (latched input)
    dir: u32,        // DIR        0x514
    detectmode: u32, // DETECTMODE 0x524
    pin_cnf: [u32; 32],
    /// Derived only from valid PIN_CNF.PULL fields, not snapshot registers.
    /// Direction/external drive are applied dynamically when IN is read.
    #[serde(skip)]
    pull_apply: u32,
    #[serde(skip)]
    pull_level: u32,
    /// Number of physical pins on this port.  nRF52840 P0 = 32, P1 = 16.
    /// Writes to pins >= num_pins are discarded; reads return 0.
    num_pins: u32,
    /// Pins the outside world is holding. A PIN_CNF pull applies only where
    /// this bit is clear, so a button on the pad wins over the weak resistor.
    /// Not a register: snapshots stay the register file they were.
    #[serde(skip)]
    external: u32,
}

impl Default for Nrf52Gpio {
    fn default() -> Self {
        Self {
            odr: 0,
            idr: 0,
            dir: 0,
            detectmode: 0,
            pin_cnf: [0u32; 32],
            pull_apply: 0,
            pull_level: 0,
            num_pins: 32,
            external: 0,
        }
    }
}

impl Nrf52Gpio {
    /// Build a port with a non-default pin count (e.g. 16 for nRF52840 P1).
    fn with_num_pins(num_pins: u32) -> Self {
        Self {
            num_pins,
            ..Self::default()
        }
    }

    /// Bitmask covering the valid pins for this port.
    #[inline]
    fn pin_mask(&self) -> u32 {
        if self.num_pins >= 32 {
            0xFFFF_FFFF
        } else {
            (1u32 << self.num_pins) - 1
        }
    }

    /// IN as silicon presents it: the pin level. An output (DIR=1) drives its
    /// pin with OUT. An input nothing outside is holding takes its level from
    /// PIN_CNF.PULL (bits 3:2: 0 disabled, 1 pull-down, 3 pull-up; the same
    /// encoding on nRF51, RM v3.0 §14.2, and nRF52840, PS §6.9.2.10);
    /// otherwise it reads the latched external level. An external driver
    /// recorded by `set_external_input` wins over the weak pull.
    ///
    /// The micro:bit V1 DAL depends on this: its panic loop configures P0.19
    /// (the reset-button line) as an input with pull-up and resets the chip
    /// whenever it reads low, so without the pull a panic rebooted at once
    /// instead of showing its code.
    fn effective_in(&self) -> u32 {
        // With no enabled resistor, external inputs already live in IDR.
        // Reserved PULL encodings clear the derived mask just like disabled.
        if self.pull_apply == 0 {
            return (self.odr & self.dir) | (self.idr & !self.dir);
        }
        let undriven = !self.dir;
        let from_pull = undriven & self.pull_apply & !self.external;
        let from_latch = undriven & !from_pull;
        (self.odr & self.dir) | (self.pull_level & from_pull) | (self.idr & from_latch)
    }

    /// DIR and PIN_CNF[n].DIR name the same hardware bits (Nordic GPIO
    /// specification). Keep both snapshot fields coherent without changing
    /// the input buffer, resistor, drive or sense configuration.
    fn set_direction(&mut self, value: u32) {
        let next = value & self.pin_mask();
        let mut changed = self.dir ^ next;
        self.dir = next;
        while changed != 0 {
            let pin = changed.trailing_zeros() as usize;
            self.pin_cnf[pin] = (self.pin_cnf[pin] & !1) | ((next >> pin) & 1);
            changed &= changed - 1;
        }
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            // OUTSET and OUTCLR read the current OUT latch.
            0x504 | 0x508 | 0x50C => self.odr,
            // IN reflects the physical pin level (Nordic PS §6.10): see
            // `effective_in`.
            0x510 => self.effective_in(),
            // Read aliases: DIRSET and DIRCLR read the current DIR value.
            0x514 | 0x518 | 0x51C => self.dir,
            0x524 => self.detectmode,
            0x700..=0x77C if offset % 4 == 0 => {
                let k = ((offset - 0x700) / 4) as usize;
                if k < self.num_pins as usize {
                    self.pin_cnf[k]
                } else {
                    0
                }
            }
            _ => {
                crate::census_reg!("gpio:Nrf52Gpio", offset, "read");
                0
            }
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) {
        let mask = self.pin_mask();
        match offset {
            0x504 => self.odr = value & mask,
            0x508 => self.odr |= value & mask,
            0x50C => self.odr &= !(value & mask),
            0x510 => self.idr = value,
            // Engine-internal, NOT a silicon register (the GPIO block is
            // reserved above PIN_CNF[31]): a peripheral that owns a pad
            // (GPIOTE in Task mode) latches the one pin it drives, `value` =
            // PIN [4:0] | LEVEL [8]. A whole-word IN write from the owner's
            // shadow used to reset every OTHER pin's latched external level —
            // the micro:bit V2 buttons then read "pressed" after CODAL's first
            // GPIOTE drive. See `NRF52_GPIO_PAD_LATCH`.
            NRF52_GPIO_PAD_LATCH => {
                let bit = 1u32 << (value & 0x1F);
                if value & (1 << 8) != 0 {
                    self.idr |= bit;
                } else {
                    self.idr &= !bit;
                }
            }
            0x514 => self.set_direction(value),
            0x518 => self.set_direction(self.dir | value),
            0x51C => self.set_direction(self.dir & !value),
            0x524 => self.detectmode = value,
            0x700..=0x77C if offset % 4 == 0 => {
                let k = ((offset - 0x700) / 4) as usize;
                if k < self.num_pins as usize {
                    self.pin_cnf[k] = value;
                    // PIN_CNF[n].DIR (bit 0) is the authoritative direction for
                    // pin n; the bulk DIR register mirrors those bits. Arduino
                    // / nrfx configure via PIN_CNF only — without this sync,
                    // pad_level (OUT∩DIR) never sees digitalWrite and LogicTap
                    // stays silent on nRF LEDs.
                    let bit = 1u32 << k;
                    // Disabled/reserved encodings retain the latched level.
                    // Cache only resistor configuration, never pad/direction
                    // decisions: external drivers and DIR writes remain live.
                    self.pull_apply &= !bit;
                    self.pull_level &= !bit;
                    match (value >> 2) & 3 {
                        1 => self.pull_apply |= bit,
                        3 => {
                            self.pull_apply |= bit;
                            self.pull_level |= bit;
                        }
                        _ => {}
                    }
                    if value & 1 != 0 {
                        self.dir |= bit & mask;
                    } else {
                        self.dir &= !bit;
                    }
                }
            }
            _ => {
                crate::census_reg!("gpio:Nrf52Gpio", offset, "write");
            }
        }
    }
}

/// Pulls configured by a pad-control block outside the GPIO block (Kinetis
/// `PORTx_PCRn`, RA `PmnPFS`, i.MX RT IOMUXC `SW_PAD_CTL`), as the bus last
/// handed them to the port ([`crate::pins::PinPort::set_config_pull`]). Not
/// registers of this block, so never serialized.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ConfigPulls {
    /// Pins with a pull enabled.
    apply: u32,
    /// The rail of each enabled pull (1 up).
    level: u32,
}

impl ConfigPulls {
    /// The pull on `pin`.
    fn get(self, pin: u8) -> crate::pins::Pull {
        if pin >= 32 || (self.apply >> pin) & 1 == 0 {
            crate::pins::Pull::None
        } else if (self.level >> pin) & 1 != 0 {
            crate::pins::Pull::Up
        } else {
            crate::pins::Pull::Down
        }
    }

    /// Set the pull on `pin`.
    fn set(&mut self, pin: u8, pull: crate::pins::Pull) {
        if pin >= 32 {
            return;
        }
        let bit = 1u32 << pin;
        self.apply &= !bit;
        self.level &= !bit;
        match pull {
            crate::pins::Pull::None => {}
            crate::pins::Pull::Up => {
                self.apply |= bit;
                self.level |= bit;
            }
            crate::pins::Pull::Down => self.apply |= bit,
        }
    }

    /// `latch` with every pin of `undriven` that has a pull and is not in
    /// `external` replaced by the pull's rail.
    #[inline]
    fn fold(self, latch: u32, undriven: u32, external: u32) -> u32 {
        let from_pull = undriven & self.apply & !external;
        (latch & !from_pull) | (self.level & from_pull)
    }
}

// ── NXP Kinetis (KW41Z GPIOA/B/C) ────────────────────────────────────────────
// PDOR @0x0 (data output), PSOR @0x4 (set, w1s), PCOR @0x8 (clear, w1c),
// PTOR @0xC (toggle), PDIR @0x10 (data input), PDDR @0x14 (data direction).
//
// The pull is not a GPIO register on Kinetis: PORTx_PCRn.PE/PS hold it. The
// bus hands it over through `PinPort::set_config_pull` after every PORT write
// (`crate::pins::PadControl::KinetisPcr`), and PDIR reads the pull's rail on
// an input nothing outside holds.
#[derive(Debug, Default, serde::Serialize)]
pub struct KinetisGpio {
    pdor: u32, // 0x00 output
    pdir: u32, // 0x10 input
    pddr: u32, // 0x14 direction
    /// Pins the outside world is holding. Not a register.
    #[serde(skip)]
    external: u32,
    /// The PORT block's pull per pin, as the bus last handed it over.
    #[serde(skip)]
    pulls: ConfigPulls,
}

impl KinetisGpio {
    /// PDIR: the latched input, with an input's pull (PORTx_PCRn) on the pads
    /// nothing outside holds. Output pins read the latch as before.
    fn pdir_view(&self) -> u32 {
        self.pulls.fold(self.pdir, !self.pddr, self.external)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.pdor,
            0x10 => self.pdir_view(),
            0x14 => self.pddr,
            _ => {
                crate::census_reg!("gpio:KinetisGpio", offset, "read");
                0
            }
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) {
        match offset {
            0x00 => self.pdor = value,   // PDOR
            0x04 => self.pdor |= value,  // PSOR: set 1s
            0x08 => self.pdor &= !value, // PCOR: clear 1s
            0x0C => self.pdor ^= value,  // PTOR: toggle
            0x14 => self.pddr = value,   // PDDR
            _ => {
                crate::census_reg!("gpio:KinetisGpio", offset, "write");
            }
        }
    }
}

// ── Silicon Labs EFR32 Series 2 (xG21–xG29) ──────────────────────────────────
// One port of the single GPIO block: GPIO_PORT_TypeDef (simplicity_sdk
// efr32mg26_gpio_port.h, sisdk-2025.6). The block packs four of these structs
// at a 0x30-byte stride starting at block+0x30; each port is modelled here as
// its own window at the true struct base. Register map: CTRL @0x00, MODEL
// @0x04 (pins 0..7), MODEH @0x0C (pins 8..15), DOUT @0x10, DIN @0x14.
//
// Mode is 4 bits per pin: 0 DISABLED, 1 INPUT, 2 INPUTPULL, 3 INPUTPULLFILTER,
// 4 PUSHPULL, 5 PUSHPULLALT, 6 WIREDOR, 7 WIREDORPULLDOWN, 8 WIREDAND,
// 9 WIREDANDFILTER, 10 WIREDANDPULLUP, 11 WIREDANDPULLUPFILTER, 12..15 the
// WIREDANDALT twins of 8..11 (`_GPIO_P_MODEL_MODE0_*`). This model implements
// the digital truth of that table: push-pull outputs drive the pin, WIREDOR is
// open-SOURCE (drives only a 1), WIREDAND is open-DRAIN (drives only a 0), a
// released WIREDORPULLDOWN pin sits low and a released WIREDAND*PULLUP* pin
// high, and DIN reads the pin — the same contract the STM32 families above
// implement.
//
// NOT modelled (documented in configs/chips/efr32mg26.yaml): the block-level
// SET/CLR/TGL aliases at +0x1000/+0x2000/+0x3000 (outside this port window),
// the ROUTE pin-mux registers (they live in the GPIO block head, not in the
// port struct), CTRL slew-rate/drive-strength fields (stored, no behaviour),
// the glitch filters and the ALT drive-strength set, and the
// EM4 wakeup / EXTI path (GPIO IF/IEN live in the block head).
#[derive(Debug, serde::Serialize)]
pub struct Efr32s2Gpio {
    ctrl: u32,  // 0x00
    model: u32, // 0x04
    modeh: u32, // 0x0C
    dout: u32,  // 0x10
    din: u32,   // 0x14 — latched external (button/sensor) input
    /// Bonded pins on this physical port. Most Series-2 parts expose up to
    /// 16 per port; small packages such as EFR32BG22 Port A expose fewer.
    num_pins: u8,
    /// Mode masks decoded from MODEL/MODEH. DIN is read on every instruction
    /// by the GPIO edge pass, and the nibble scan used to run on that read.
    /// A mode write is the only thing that changes them. Not registers.
    #[serde(skip)]
    cached_push_pull: u32,
    /// WIREDOR / WIREDORPULLDOWN: open-source, drives only a 1.
    #[serde(skip)]
    cached_wired_or: u32,
    /// WIREDAND*: open-drain, drives only a 0.
    #[serde(skip)]
    cached_wired_and: u32,
    /// Pins in INPUTPULL / INPUTPULLFILTER (DOUT picks the rail).
    #[serde(skip)]
    cached_pull: u32,
    /// WIREDORPULLDOWN pins: pulled down while released.
    #[serde(skip)]
    cached_or_down: u32,
    /// WIREDAND*PULLUP* pins: pulled up while released.
    #[serde(skip)]
    cached_and_up: u32,
    /// Pins the outside world is holding; the pull applies only where this
    /// bit is clear. Not a register.
    #[serde(skip)]
    external: u32,
}

impl Default for Efr32s2Gpio {
    fn default() -> Self {
        Self {
            // _GPIO_P_CTRL_RESETVALUE: slewrate fields reset non-zero.
            ctrl: 0x0040_0040,
            model: 0,
            modeh: 0,
            dout: 0,
            din: 0,
            num_pins: 16,
            cached_push_pull: 0,
            cached_wired_or: 0,
            cached_wired_and: 0,
            cached_pull: 0,
            cached_or_down: 0,
            cached_and_up: 0,
            external: 0,
        }
    }
}

impl Efr32s2Gpio {
    fn with_num_pins(num_pins: u8) -> Self {
        assert!((1..=16).contains(&num_pins));
        Self {
            num_pins,
            ..Self::default()
        }
    }

    #[inline]
    fn pin_mask(&self) -> u32 {
        (1u32 << self.num_pins) - 1
    }

    #[inline]
    fn mode_mask(nibbles: u8) -> u32 {
        match nibbles {
            0 => 0,
            8.. => u32::MAX,
            n => (1u32 << (u32::from(n) * 4)) - 1,
        }
    }

    /// The 4-bit mode field of `pin` (MODEL for pins 0..7, MODEH for 8..15).
    fn mode_nibble(&self, pin: u32) -> u32 {
        let reg = if pin < 8 { self.model } else { self.modeh };
        (reg >> ((pin % 8) * 4)) & 0xF
    }

    fn mask_where(&self, pred: impl Fn(u32) -> bool) -> u32 {
        (0..u32::from(self.num_pins))
            .filter(|&pin| pred(self.mode_nibble(pin)))
            .fold(0, |m, pin| m | (1 << pin))
    }

    /// Refresh the mode masks from MODEL and MODEH. Called on every write of
    /// those registers.
    fn recompute_drive_masks(&mut self) {
        self.cached_push_pull = self.mask_where(|m| matches!(m, 4 | 5));
        self.cached_wired_or = self.mask_where(|m| matches!(m, 6 | 7));
        self.cached_wired_and = self.mask_where(|m| m >= 8);
        self.cached_pull = self.mask_where(|m| matches!(m, 2 | 3));
        self.cached_or_down = self.mask_where(|m| m == 7);
        self.cached_and_up = self.mask_where(|m| matches!(m, 10 | 11 | 14 | 15));
    }

    /// Mask of pins whose output stage drives the pad right now: push-pull
    /// always, WIREDOR only a 1, WIREDAND only a 0.
    fn driven_mask(&self) -> u32 {
        self.cached_push_pull
            | (self.cached_wired_or & self.dout)
            | (self.cached_wired_and & !self.dout)
    }

    /// Undriven pins sitting on a pull, and the subset pulled up: INPUTPULL*
    /// on the rail DOUT picks, a released WIREDORPULLDOWN down, a released
    /// WIREDAND*PULLUP* up.
    fn pull_masks(&self) -> (u32, u32) {
        let pulled =
            (self.cached_pull | self.cached_or_down | self.cached_and_up) & !self.driven_mask();
        let up = (self.cached_pull & self.dout) | self.cached_and_up;
        (pulled, up)
    }

    /// The pull rail `pin` sits on when nothing drives it, if any.
    fn pull_of(&self, pin: u8) -> Option<bool> {
        let bit = 1u32 << pin;
        let (pulled, up) = self.pull_masks();
        (pulled & bit != 0).then_some(up & bit != 0)
    }

    /// DIN as silicon presents it: the *pin* level, not a bare latch. A
    /// driving output stage sets its pin, so reading DIN returns what DOUT is
    /// driving; a pulled pin nothing outside holds reads its rail; a released
    /// wired pin and every other input take the latched external level. Same
    /// contract as V2Gpio::effective_idr.
    fn effective_din(&self) -> u32 {
        let driven = self.driven_mask();
        let (pulled, up) = self.pull_masks();
        let from_pull = pulled & !self.external;
        let from_latch = !driven & !from_pull;
        ((self.dout & driven) | (up & from_pull) | (self.din & from_latch)) & self.pin_mask()
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.ctrl,
            0x04 => self.model,
            0x0C => self.modeh,
            0x10 => self.dout,
            0x14 => self.effective_din(),
            _ => {
                crate::census_reg!("gpio:Efr32s2Gpio", offset, "read");
                0
            }
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) {
        match offset {
            0x00 => self.ctrl = value,
            0x04 => {
                self.model = value & Self::mode_mask(self.num_pins.min(8));
                self.recompute_drive_masks();
            }
            0x0C => {
                self.modeh = value & Self::mode_mask(self.num_pins.saturating_sub(8));
                self.recompute_drive_masks();
            }
            // DOUT/DIN are at most 16 bits wide. `num_pins` masks bits not
            // bonded on this package. DIN is read-only for firmware — like
            // silicon, a store to it is ignored; external input arrives via
            // set_external_input.
            0x10 => self.dout = value & self.pin_mask(),
            _ => {
                crate::census_reg!("gpio:Efr32s2Gpio", offset, "write");
            }
        }
    }
}

// ── Silicon Labs EFM32 Series 0 (Gecko G/GG/LG/WG/TG/ZG/HG) GPIO port ───────
// One GPIO_P_TypeDef. Series 0 packs its six ports (A..F) at a 0x24 stride
// from the GPIO block base (0x40006000 on every Series-0 part), with the
// block-level EXTI/ROUTE/INSENSE registers from +0x100. Each port is modelled
// as its own 0x24 window, exactly as the Series-2 ports are.
//
// Register map — Gecko SDK `efm32gg_gpio_p.h` (GPIO_P_TypeDef):
//   CTRL 0x00, MODEL 0x04, MODEH 0x08, DOUT 0x0C, DOUTSET 0x10, DOUTCLR 0x14,
//   DOUTTGL 0x18, DIN 0x1C (read-only), PINLOCKN 0x20.
// The Series-2 port struct is NOT this map (DOUT 0x10, DIN 0x14, no
// SET/CLR/TGL words) — that is why this is a separate family.
//
// MODEn nibbles (`_GPIO_P_MODEL_MODE0_*`): 0 DISABLED, 1 INPUT,
// 2 INPUTPULL, 3 INPUTPULLFILTER, 4 PUSHPULL, 5 PUSHPULLDRIVE,
// 6 WIREDOR, 7 WIREDORPULLDOWN, 8 WIREDAND, 9 WIREDANDFILTER,
// 10 WIREDANDPULLUP, 11 WIREDANDPULLUPFILTER, 12 WIREDANDDRIVE,
// 13 WIREDANDDRIVEFILTER, 14 WIREDANDDRIVEPULLUP, 15 WIREDANDDRIVEPULLUPFILTER.
// WIREDOR is an open-SOURCE output (drives only a 1); WIREDAND is open-DRAIN
// (drives only a 0). DISABLED turns the input buffer off, so DIN reads 0 —
// with DOUT = 1 it still pulls the pad up.
//
// NOT modelled, deliberately: CTRL drive strength (stored, no behaviour), the
// glitch filters, PINLOCKN enforcement (stored clear-only; a locked pin's MODE
// still accepts writes — warned), and the block head (EXTI, ROUTE, INSENSE,
// EM4 wake), which is outside these windows and unmapped in the chip YAMLs.
//
// Series 1 (`series1`) is the same port with a different map — Gecko SDK
// `efm32pg1b_gpio_p.h` / `efm32pg1b_gpio.h`: 0x10/0x14 RESERVED0 (no
// DOUTSET/DOUTCLR), OVTDIS @0x28 (mask 0xFFFF), CTRL reset 0x00500050 and
// mask 0x10711071 (drive strength / slew rate for both drive sets). The
// MODEn nibble encoding is identical. Ports sit at a 0x30 stride from
// 0x4000A000.
#[derive(Debug, serde::Serialize)]
pub struct Efm32s0Gpio {
    ctrl: u32,     // 0x00
    model: u32,    // 0x04
    modeh: u32,    // 0x08
    dout: u32,     // 0x0C
    din: u32,      // 0x1C — latched external (button/sensor) input
    pinlockn: u32, // 0x20
    ovtdis: u32,   // 0x28 — Series 1 only
    /// Series-1 register map (see the block comment). Not a register.
    series1: bool,
    /// Pins the outside world is holding; a pull applies only where this bit
    /// is clear. Not a register.
    #[serde(skip)]
    external: u32,
    /// Decoded from MODEL/MODEH/DOUT by [`Self::recompute`] on every write
    /// of those registers: DIN is read on every instruction by the GPIO edge
    /// pass. Not registers.
    #[serde(skip)]
    cached_driven: u32,
    #[serde(skip)]
    cached_pulled: u32,
    #[serde(skip)]
    cached_up: u32,
    #[serde(skip)]
    cached_disabled: u32,
}

impl Default for Efm32s0Gpio {
    fn default() -> Self {
        Self {
            ctrl: 0,
            model: 0,
            modeh: 0,
            dout: 0,
            din: 0,
            // _GPIO_P_PINLOCKN_RESETVALUE: every pin unlocked.
            pinlockn: 0xFFFF,
            ovtdis: 0,
            series1: false,
            external: 0,
            cached_driven: 0,
            cached_pulled: 0,
            cached_up: 0,
            // Every pin resets to DISABLED.
            cached_disabled: 0xFFFF,
        }
    }
}

impl Efm32s0Gpio {
    fn series1() -> Self {
        Self {
            // _GPIO_P_CTRL_RESETVALUE (efm32pg1b_gpio.h).
            ctrl: 0x0050_0050,
            series1: true,
            ..Self::default()
        }
    }

    /// The 4-bit mode field of `pin` (MODEL for pins 0..7, MODEH for 8..15).
    fn mode_nibble(&self, pin: u32) -> u32 {
        let reg = if pin < 8 { self.model } else { self.modeh };
        (reg >> ((pin % 8) * 4)) & 0xF
    }

    fn mask_where(&self, pred: impl Fn(u32) -> bool) -> u32 {
        (0..16u32)
            .filter(|&pin| pred(self.mode_nibble(pin)))
            .fold(0, |m, pin| m | (1 << pin))
    }

    /// Re-decode the drive and pull masks. Driven pins: push-pull always,
    /// WIREDOR only a 1, WIREDAND only a 0. Pulled (undriven) pins:
    /// INPUTPULL* on the rail DOUT picks, DISABLED up when DOUT = 1, a
    /// released WIREDORPULLDOWN down, a released WIREDAND*PULLUP* up.
    fn recompute(&mut self) {
        let push_pull = self.mask_where(|m| matches!(m, 4 | 5));
        let wired_or = self.mask_where(|m| matches!(m, 6 | 7));
        let wired_and = self.mask_where(|m| m >= 8);
        let driven = push_pull | (wired_or & self.dout) | (wired_and & !self.dout);
        let disabled = self.mask_where(|m| m == 0);
        let in_pull = self.mask_where(|m| matches!(m, 2 | 3));
        let disabled_up = disabled & self.dout;
        let or_down = self.mask_where(|m| m == 7);
        let and_up = self.mask_where(|m| matches!(m, 10 | 11 | 14 | 15));
        self.cached_driven = driven;
        self.cached_pulled = (in_pull | disabled_up | or_down | and_up) & !driven;
        self.cached_up = (in_pull & self.dout) | disabled_up | and_up;
        self.cached_disabled = disabled;
    }

    /// Mask of pins whose output stage drives the pad right now.
    fn driven_mask(&self) -> u32 {
        self.cached_driven
    }

    /// The pad level: driven pins read their drive, pulled pins nothing
    /// outside holds read the rail, everything else the latched external
    /// level.
    fn pad_level(&self) -> u32 {
        let driven = self.cached_driven;
        let from_pull = self.cached_pulled & !self.external;
        let from_latch = !driven & !from_pull;
        ((self.dout & driven) | (self.cached_up & from_pull) | (self.din & from_latch)) & 0xFFFF
    }

    /// DIN as silicon presents it: the pad level wherever the input buffer
    /// is on — every mode but DISABLED, outputs included.
    fn effective_din(&self) -> u32 {
        self.pad_level() & !self.cached_disabled
    }

    /// The pull rail `pin` sits on when nothing drives it, if any.
    fn pull_of(&self, pin: u8) -> Option<bool> {
        let bit = 1u32 << pin;
        (self.cached_pulled & bit != 0).then_some(self.cached_up & bit != 0)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.ctrl,
            0x04 => self.model,
            0x08 => self.modeh,
            0x0C => self.dout,
            // DOUTSET/CLR/TGL are write-only command words (Series 1:
            // 0x10/0x14 are reserved and read 0 too).
            0x10 | 0x14 | 0x18 => 0,
            0x1C => self.effective_din(),
            0x20 => self.pinlockn,
            0x28 if self.series1 => self.ovtdis,
            _ => {
                crate::census_reg!("gpio:Efm32s0Gpio", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        match offset {
            0x00 if self.series1 => self.ctrl = value & 0x1071_1071,
            0x00 => self.ctrl = value & 0x3,
            0x10 | 0x14 if self.series1 => {
                crate::census_reg!("gpio:Efm32s0Gpio", offset, "write");
            }
            0x28 if self.series1 => self.ovtdis = value & 0xFFFF,
            0x04 => {
                self.model = value;
                self.recompute();
            }
            0x08 => {
                self.modeh = value;
                self.recompute();
            }
            // DOUT is 16 bits on every Series-0/1 port.
            0x0C..=0x18 => {
                let v = value & 0xFFFF;
                match offset {
                    0x0C => self.dout = v,
                    0x10 => self.dout |= v,
                    0x14 => self.dout &= !v,
                    0x18 => self.dout ^= v,
                    _ => {
                        crate::census_reg!("gpio:Efm32s0Gpio", offset, "write");
                        return;
                    }
                }
                self.recompute();
            }
            // A cleared bit locks its pin until reset; a 1 cannot unlock.
            0x20 => {
                let next = self.pinlockn & value & 0xFFFF;
                if next != self.pinlockn {
                    tracing::warn!(
                        "EFM32 GPIO PINLOCKN {:#06x}: pin lock is stored but not enforced",
                        next
                    );
                }
                self.pinlockn = next;
            }
            _ => {
                crate::census_reg!("gpio:Efm32s0Gpio", offset, "write");
            }
        }
    }
}

// ── Microchip SAM (SAM D21 / D51 / E5x) PORT ─────────────────────────────────
// One GROUP of the PORT block. PORT packs its groups at a 0x80 stride
// (GROUP[0] = PA, GROUP[1] = PB, …); each group is modelled here as its own
// window at the true group base, exactly as the EFR32 Series-2 ports are.
//
// Register map — `ATSAMD21G18A.svd` (Microchip Technology Inc., Apache-2.0),
// cluster GROUP, confirmed field-by-field against that file:
//   DIR 0x00, DIRCLR 0x04, DIRSET 0x08, DIRTGL 0x0C,
//   OUT 0x10, OUTCLR 0x14, OUTSET 0x18, OUTTGL 0x1C,
//   IN 0x20 (read-only), CTRL 0x24, WRCONFIG 0x28 (write-only),
//   PMUX[16] 0x30..0x3F (8-bit), PINCFG[32] 0x40..0x5F (8-bit).
//
// ⚠️ The SET/CLR/TGL registers are NOT separate state: silicon reads all four
// DIR aliases back as DIR and all four OUT aliases back as OUT. A model that
// stored them separately would read back the last write mask instead of the
// port state, and `digitalRead()` on a pin set through OUTSET would answer
// from a register no silicon has.
//
// WRCONFIG is modelled because it is the path ASF, the Arduino SAMD core and
// CircuitPython actually use to configure a pad: one store writes PINCFG (and
// optionally PMUX) for up to 16 pins selected by PINMASK, with HWSEL choosing
// the low or the high half of the port. Dropping it would leave every pad at
// its reset config while the firmware believed it had muxed SERCOM onto them —
// silent, and the same shape as the RP2040 IO_BANK0 gap.
//
// PINCFG.PULLEN on an input pulls the pad to the rail OUT selects; IN reads
// that rail while nothing outside holds the pad (`SamGpio::effective_in`).
//
// NOT modelled, deliberately: CTRL.SAMPLING (continuous input sampling — this
// model samples on read), PINCFG.DRVSTR (stored, read back, no electrical
// effect), INEN gating the input buffer, and the PORT_IOBUS alias window at
// 0x6000_0000 (a second, single-cycle view of the same registers; it is a
// separate bus window and belongs in the chip YAML if a firmware needs it).
#[derive(Debug, Default, serde::Serialize)]
pub struct SamGpio {
    dir: u32, // 0x00 — 1 = output
    out: u32, // 0x10 — output latch
    /// 0x20 IN, the latched EXTERNAL level. Blended with the driven pins by
    /// [`SamGpio::effective_in`]; never written by firmware (IN is read-only).
    in_latch: u32,
    ctrl: u32, // 0x24
    /// PMUX[16]: two 4-bit peripheral selections per byte — PMUXE (bits 3:0)
    /// for the even pin, PMUXO (bits 7:4) for the odd one.
    pmux: [u8; 16],
    /// PINCFG[32]: PMUXEN bit 0, INEN bit 1, PULLEN bit 2, DRVSTR bit 6.
    pincfg: [u8; 32],
    /// Pins the outside world is holding; a PULLEN pull applies only where
    /// this bit is clear. Not a register.
    #[serde(skip)]
    external: u32,
}

impl SamGpio {
    /// Mask of pins whose pad is handed to a peripheral (PINCFG.PMUXEN).
    fn pmuxen_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (pin, cfg) in self.pincfg.iter().enumerate() {
            if cfg & 0x1 != 0 {
                mask |= 1u32 << pin;
            }
        }
        mask
    }

    /// Mask of pins this port drives as a GPIO output: DIR set AND the pad not
    /// muxed away to a peripheral. A PMUXEN pad is driven by whoever owns the
    /// function, so DIR alone does not make the port the driver.
    fn output_mask(&self) -> u32 {
        self.dir & !self.pmuxen_mask()
    }

    /// Mask of input pins (DIR clear) with PINCFG.PULLEN set: OUT picks the
    /// rail (1 up, 0 down; SAM D21 datasheet §23.6.3.1, table 23-2).
    fn pull_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (pin, cfg) in self.pincfg.iter().enumerate() {
            if cfg & 0x4 != 0 {
                mask |= 1u32 << pin;
            }
        }
        mask & !self.dir
    }

    /// IN as silicon presents it: the *pin* level, not a bare latch. A pin the
    /// port drives reads back what OUT is driving — `digitalRead()` on an
    /// OUTPUT pin is a common Arduino idiom and must not read 0 forever. An
    /// input with PULLEN that nothing outside holds reads the rail OUT
    /// selects. Every other pin reads the latched external level. Same
    /// contract as `V2Gpio::effective_idr` and `Efr32s2Gpio::effective_din`.
    fn effective_in(&self) -> u32 {
        let driven = self.output_mask();
        let from_pull = self.pull_mask() & !driven & !self.external;
        let from_latch = !driven & !from_pull;
        (self.out & driven) | (self.out & from_pull) | (self.in_latch & from_latch)
    }

    /// Pack four consecutive 8-bit registers into the word at `base + n*4`.
    fn packed(bytes: &[u8], index: usize) -> u32 {
        let mut word = 0u32;
        for i in 0..4 {
            if let Some(b) = bytes.get(index + i) {
                word |= (*b as u32) << (i * 8);
            }
        }
        word
    }

    fn unpack(bytes: &mut [u8], index: usize, value: u32) {
        for i in 0..4 {
            if let Some(b) = bytes.get_mut(index + i) {
                *b = ((value >> (i * 8)) & 0xFF) as u8;
            }
        }
    }

    /// WRCONFIG: bulk PINCFG/PMUX write. PINMASK[15:0] selects pins within the
    /// half of the port chosen by HWSEL[31] (0 = pins 0..15, 1 = 16..31);
    /// WRPINCFG[30] and WRPMUX[28] each gate whether that half of the payload
    /// is applied. The PINCFG payload arrives as separate bits — PMUXEN[16],
    /// INEN[17], PULLEN[18], DRVSTR[22] — and is reassembled into the PINCFG
    /// byte layout here.
    fn write_wrconfig(&mut self, value: u32) {
        let pinmask = value & 0xFFFF;
        let base = if (value >> 31) & 1 == 1 { 16usize } else { 0 };
        let write_pincfg = (value >> 30) & 1 == 1;
        let write_pmux = (value >> 28) & 1 == 1;

        let cfg = (((value >> 16) & 1) as u8)
            | ((((value >> 17) & 1) as u8) << 1)
            | ((((value >> 18) & 1) as u8) << 2)
            | ((((value >> 22) & 1) as u8) << 6);
        let pmux = ((value >> 24) & 0xF) as u8;

        for i in 0..16usize {
            if pinmask & (1u32 << i) == 0 {
                continue;
            }
            let pin = base + i;
            if write_pincfg {
                self.pincfg[pin] = cfg;
            }
            if write_pmux {
                let byte = pin / 2;
                self.pmux[byte] = if pin % 2 == 0 {
                    (self.pmux[byte] & 0xF0) | pmux
                } else {
                    (self.pmux[byte] & 0x0F) | (pmux << 4)
                };
            }
        }
    }

    /// The 4-bit PMUX selection for `pin`, or `None` when the pad is not muxed
    /// to a peripheral. Null over a guess: a pad with PMUXEN clear is a GPIO,
    /// whatever stale value PMUX happens to hold.
    fn pmux_of(&self, pin: u8) -> Option<u8> {
        let pin = pin as usize;
        if pin >= 32 || self.pincfg[pin] & 0x1 == 0 {
            return None;
        }
        let byte = self.pmux[pin / 2];
        Some(if pin % 2 == 0 { byte & 0xF } else { byte >> 4 })
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            // All four DIR aliases read back DIR, all four OUT aliases read
            // back OUT — silicon has one register behind each set.
            0x00 | 0x04 | 0x08 | 0x0C => self.dir,
            0x10 | 0x14 | 0x18 | 0x1C => self.out,
            0x20 => self.effective_in(),
            0x24 => self.ctrl,
            // WRCONFIG is write-only; silicon returns 0.
            0x28 => 0,
            0x30..=0x3F => Self::packed(&self.pmux, (offset - 0x30) as usize),
            0x40..=0x5F => Self::packed(&self.pincfg, (offset - 0x40) as usize),
            _ => {
                crate::census_reg!("gpio:SamGpio", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        match offset {
            0x00 => self.dir = value,
            0x04 => self.dir &= !value, // DIRCLR
            0x08 => self.dir |= value,  // DIRSET
            0x0C => self.dir ^= value,  // DIRTGL
            0x10 => self.out = value,
            0x14 => self.out &= !value, // OUTCLR
            0x18 => self.out |= value,  // OUTSET
            0x1C => self.out ^= value,  // OUTTGL
            // IN is read-only for firmware, exactly as on silicon. External
            // input arrives through GpioFamily::set_external_input.
            0x20 => {}
            0x24 => self.ctrl = value,
            0x28 => self.write_wrconfig(value),
            0x30..=0x3F => Self::unpack(&mut self.pmux, (offset - 0x30) as usize, value),
            0x40..=0x5F => Self::unpack(&mut self.pincfg, (offset - 0x40) as usize, value),
            _ => {
                crate::census_reg!("gpio:SamGpio", offset, "write");
            }
        }
    }
}

// ── NXP i.MX RT GPIO (IMXRT1060RM §12) ───────────────────────────────────────
// DR @0x00, GDIR @0x04 (1=output), PSR @0x08 (pad status / input latch),
// ICR1 @0x0C / ICR2 @0x10 (interrupt configuration, 2 bits per pin),
// IMR @0x14, ISR @0x18 (write-1-to-clear), EDGE_SEL @0x1C,
// DR_SET @0x84, DR_CLEAR @0x88, DR_TOGGLE @0x8C (write-only w1s variants).
//
// The pull lives in IOMUXC `SW_PAD_CTL_PAD_*` (PKE/PUE/PUS), handed over by the
// bus (`crate::pins::PadControl::ImxrtPadCtl`); PSR reads it on an input pad
// nothing outside holds.
#[derive(Debug, Default, serde::Serialize)]
pub struct ImxrtGpio {
    dr: u32,       // 0x00 data output
    gdir: u32,     // 0x04 direction
    psr: u32,      // 0x08 input latch (host/button injection)
    icr1: u32,     // 0x0C pins 0..15
    icr2: u32,     // 0x10 pins 16..31
    imr: u32,      // 0x14
    isr: u32,      // 0x18 (w1c)
    edge_sel: u32, // 0x1C
    /// Pins the outside world is holding. Not a register.
    #[serde(skip)]
    external: u32,
    /// The IOMUXC pad pulls, as the bus last handed them over.
    #[serde(skip)]
    pulls: ConfigPulls,
}

impl ImxrtGpio {
    fn psr_view(&self) -> u32 {
        let input = self.pulls.fold(self.psr, !self.gdir, self.external);
        (self.dr & self.gdir) | (input & !self.gdir)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            // DR reads back the output latch for output pins and the pad
            // (PSR) for input pins (IMXRT1050RM §12.5.1; the MCUXpresso
            // GPIO_PinRead reads DR).
            0x00 => self.psr_view(),
            0x04 => self.gdir,
            0x08 => self.psr_view(),
            0x0C => self.icr1,
            0x10 => self.icr2,
            0x14 => self.imr,
            0x18 => self.isr,
            0x1C => self.edge_sel,
            _ => 0, // DR_SET/CLEAR/TOGGLE are write-only
        }
    }

    /// Latch ISR bits for the pad edges/levels between `old` and `new` pad
    /// states, per ICR (00 low level, 01 high level, 10 rising, 11 falling)
    /// or EDGE_SEL (any edge). IMXRT1060RM §12.5.
    fn latch_interrupts(&mut self, old: u32, new: u32) {
        for pin in 0..32 {
            let bit = 1u32 << pin;
            let was = old & bit != 0;
            let is = new & bit != 0;
            let hit = if self.edge_sel & bit != 0 {
                was != is
            } else {
                let icr = if pin < 16 {
                    (self.icr1 >> (pin * 2)) & 3
                } else {
                    (self.icr2 >> ((pin - 16) * 2)) & 3
                };
                match icr {
                    0 => !is,
                    1 => is,
                    2 => !was && is,
                    _ => was && !is,
                }
            };
            if hit {
                self.isr |= bit;
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        let before = self.psr_view();
        match offset {
            0x00 => self.dr = value,
            0x04 => self.gdir = value,
            0x08 => self.psr = value, // input latch via set_gpio_input
            0x0C => self.icr1 = value,
            0x10 => self.icr2 = value,
            0x14 => self.imr = value,
            0x18 => self.isr &= !value,
            0x1C => self.edge_sel = value,
            0x84 => self.dr |= value,  // DR_SET
            0x88 => self.dr &= !value, // DR_CLEAR
            0x8C => self.dr ^= value,  // DR_TOGGLE
            _ => {}
        }
        if offset == 0x08 {
            let after = self.psr_view();
            self.latch_interrupts(before, after);
        }
    }
}

/// `PmnPFS.PSEL` of the GPT GTIOCnA/B pin functions.
const RA_PSEL_GPT: u32 = 0b00011;

// ── Renesas RA PORT (RA4M1 / R7FA4M1, R01UH0887 §19) ─────────────────────────
// Port n @ 0x40040000 + n*0x20. 16 pins. FSP IOPORT v1 uses 32-bit PCNTR*:
//   PCNTR1 @0x00: PDR[15:0] direction, PODR[31:16] output data
//   PCNTR2 @0x04: PIDR[15:0] input (EIDR[31:16] unused here)
//   PCNTR3 @0x08: POSR[15:0] set PODR, PORR[31:16] clear PODR (write-only)
//
// The input pull-up is PmnPFS.PCR, outside this block; the bus hands it over
// (`crate::pins::PadControl::RaPfs`) and PIDR reads it on an input pad nothing
// outside holds. PmnPFS PDR/PODR are the same flip-flops as PCNTR1's, so a
// PmnPFS store sets them too (`PadControl::output_write`).
//
// The 16-bit aliases of each PCNTRn are NOT in little-endian half order on
// every RA part. FSP `R7FA4M1AB.h` / `R7FA6M5BH.h` put PODR at +0x0 and PDR
// at +0x2 (EIDR +0x4 / PIDR +0x6, PORR +0x8 / POSR +0xA, EORR +0xC / EOSR
// +0xE): the upper half of the 32-bit word answers at the lower address.
// `R7FA8M1AH.h` has the natural order (PDR +0x0, PODR +0x2, ...). Chip
// YAML picks the RA4/RA6 order with `swapped_half_aliases: true`; byte
// accesses follow the 16-bit alias they fall in.
#[derive(Debug, Default, serde::Serialize)]
pub struct RaPortGpio {
    /// RA4/RA6 16-bit alias order (see above). Not a register.
    #[serde(skip)]
    swapped_halves: bool,
    pdr: u16,  // direction (1 = output)
    podr: u16, // output data
    pidr: u16, // input latch (host/button injection)
    /// Pins the outside world is holding. Not a register.
    #[serde(skip)]
    external: u16,
    /// The PFS pull-ups, as the bus last handed them over.
    #[serde(skip)]
    pulls: ConfigPulls,
    /// Pads `PmnPFS.PMR` hands to a peripheral, and each one's PSEL, as the
    /// bus last handed them over.
    #[serde(skip)]
    pmr: u16,
    #[serde(skip)]
    psel: [u8; 16],
}

impl RaPortGpio {
    fn pidr_view(&self) -> u16 {
        let input = self.pulls.fold(
            u32::from(self.pidr),
            u32::from(!self.pdr),
            u32::from(self.external),
        ) as u16;
        (self.podr & self.pdr) | (input & !self.pdr)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 => (u32::from(self.podr) << 16) | u32::from(self.pdr),
            0x04 => u32::from(self.pidr_view()),
            _ => 0,
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        match offset {
            0x00 => {
                self.pdr = value as u16;
                self.podr = (value >> 16) as u16;
            }
            0x04 => {
                // Input latch via set_gpio_input / host injection (PIDR is RO on silicon).
                self.pidr = value as u16;
            }
            0x08 => {
                let posr = value as u16;
                let porr = (value >> 16) as u16;
                self.podr |= posr;
                self.podr &= !porr;
            }
            _ => {}
        }
    }
}

/// The per-family register set of a [`GpioPort`]. Register sets are fully
/// isolated — a register from one family cannot exist on another.
// ── NXP LPC21xx/LPC22xx legacy GPIO ──────────────────────────────────────────
// One port of the APB ("slow") GPIO block: IOPIN @0x0, IOSET @0x4, IODIR @0x8,
// IOCLR @0xC (RTEMS `bsps/arm/rtl22xx/include/lpc22xx.h`, LPC22xx registers).
// IOSET reads the output latch, a write sets its 1 bits; IOCLR clears its 1
// bits and reads 0; IODIR 1 = output; IOPIN reads the pin level whatever the
// direction. Not modelled: a write to IOPIN (ignored and counted by the
// census), the PINSEL function mux (a pin given to a peripheral still reads
// its GPIO view), and any pin pull — an undriven input reads 0.
#[derive(Debug, Default, serde::Serialize)]
pub struct Lpc2xxxGpio {
    ioset: u32, // output latch
    iodir: u32,
    /// Input latch (host/button injection). Not a register.
    pin_in: u32,
    /// Pins the outside world is holding. Not a register.
    #[serde(skip)]
    external: u32,
}

impl Lpc2xxxGpio {
    fn iopin_view(&self) -> u32 {
        (self.ioset & self.iodir) | (self.pin_in & !self.iodir)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x0 => self.iopin_view(),
            0x4 => self.ioset,
            0x8 => self.iodir,
            0xC => 0, // IOCLR is write-only
            _ => {
                crate::census_reg!("gpio:Lpc2xxxGpio", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        match offset {
            0x4 => self.ioset |= value,
            0x8 => self.iodir = value,
            0xC => self.ioset &= !value,
            _ => {
                crate::census_reg!("gpio:Lpc2xxxGpio", offset, "write");
            }
        }
    }
}

// ── QuickLogic EOS S3 MISC IO ────────────────────────────────────────────────
// The eight M4-side GPIOs live in two MISC_CTRL words: IO_INPUT @0x100 and
// IO_OUTPUT @0x104 (qorc-sdk `eoss3_dev.h`; `HAL_GPIO_Read` reads bit n of
// IO_INPUT, `HAL_GPIO_Write` read-modify-writes bit n of IO_OUTPUT). The port
// window starts at IO_INPUT. IO_OUTPUT holds bits [7:0] and drives the pads;
// IO_INPUT reads the pad inputs only, as in Renode's `EOSS3_IntrCtrl`. Not
// modelled: the IO_MUX pad controls (output enable, receive enable, pulls),
// so every pad is driven from IO_OUTPUT, and the GPIO interrupt registers in
// the interrupt controller at 0x4000_4800.
#[derive(Debug, Default, serde::Serialize)]
pub struct EosS3Gpio {
    io_output: u32,
    /// Input latch (host/button injection), read through IO_INPUT.
    pin_in: u32,
    /// Pins the outside world is holding. Not a register.
    #[serde(skip)]
    external: u32,
}

impl EosS3Gpio {
    const PINS: u32 = 0xFF;

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x0 => self.pin_in & Self::PINS,
            0x4 => self.io_output,
            _ => {
                crate::census_reg!("gpio:EosS3Gpio", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        match offset {
            0x4 => self.io_output = value & Self::PINS,
            _ => {
                crate::census_reg!("gpio:EosS3Gpio", offset, "write");
            }
        }
    }
}

// ── Analog Devices (Maxim) MAX32650 GPIO ─────────────────────────────────────
// One 32-pin port. Offsets from MSDK `MAX32650/Include/gpio_regs.h`; driver
// use from `PeriphDrivers/Source/GPIO/gpio_reva.c` and `gpio_me10.c`:
// EN @0x00 (1 = GPIO function, 0 = alternate function) with EN_SET/EN_CLR
// @0x04/0x08, OUT_EN @0x0C with SET/CLR @0x10/0x14, OUT @0x18 with the
// write-only OUT_SET/OUT_CLR @0x1C/0x20, IN @0x24, IN_EN @0x30, PDPU_SEL0/1
// @0x60/0x64, AF_SEL @0x68 with SET/CLR @0x6C/0x70, DS_SEL0/1 @0xB0/0xB4,
// PSSEL @0xB8, VSSEL @0xC0. A pad is driven while EN and OUT_EN are both
// set; IN reads the pad level masked by IN_EN. `MXC_GPIO_Config` selects a
// pull-up with PDPU_SEL0 = 1, PDPU_SEL1 = 0 and a pull-down with the
// reverse; PSSEL (weak/strong) only changes the strength. Reset: EN and
// IN_EN all ones, the rest 0 (Renode `MAX32650_GPIO`; the MSDK SVD has no
// per-register reset values, and Renode's OUT_EN reset 0x0800_0000 has no
// second source, so it is not adopted). Not modelled: the interrupt and
// wake-up registers 0x28..0x5C (read 0, census) and the alternate-function
// routing (an EN = 0 pad reports AF and is not driven by this port).
#[derive(Debug, serde::Serialize)]
pub struct Max32650Gpio {
    en: u32,
    out_en: u32,
    out: u32,
    in_en: u32,
    pdpu_sel0: u32,
    pdpu_sel1: u32,
    af_sel: u32,
    ds_sel0: u32,
    ds_sel1: u32,
    pssel: u32,
    vssel: u32,
    /// Input latch (host/button injection). Not a register.
    pin_in: u32,
    /// Pins the outside world is holding. Not a register.
    #[serde(skip)]
    external: u32,
}

impl Default for Max32650Gpio {
    fn default() -> Self {
        Self {
            en: u32::MAX,
            out_en: 0,
            out: 0,
            in_en: u32::MAX,
            pdpu_sel0: 0,
            pdpu_sel1: 0,
            af_sel: 0,
            ds_sel0: 0,
            ds_sel1: 0,
            pssel: 0,
            vssel: 0,
            pin_in: 0,
            external: 0,
        }
    }
}

impl Max32650Gpio {
    fn driven_mask(&self) -> u32 {
        self.en & self.out_en
    }

    /// Pads with exactly one of PDPU_SEL0 (up) / PDPU_SEL1 (down) set.
    fn pulled_mask(&self) -> u32 {
        self.pdpu_sel0 ^ self.pdpu_sel1
    }

    fn pull_of(&self, pin: u8) -> Option<bool> {
        let bit = 1u32 << pin;
        (self.pulled_mask() & bit != 0).then_some(self.pdpu_sel0 & bit != 0)
    }

    /// The pad level: driven pads read OUT, pulled pads nothing outside
    /// holds read the rail, everything else the latched external level.
    fn pad_level(&self) -> u32 {
        let driven = self.driven_mask();
        let from_pull = self.pulled_mask() & !driven & !self.external;
        let from_latch = !driven & !from_pull;
        (self.out & driven) | (self.pdpu_sel0 & from_pull) | (self.pin_in & from_latch)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 | 0x04 | 0x08 => self.en,
            0x0C | 0x10 | 0x14 => self.out_en,
            0x18 => self.out,
            0x1C | 0x20 => 0, // OUT_SET / OUT_CLR are write-only
            0x24 => self.pad_level() & self.in_en,
            0x30 => self.in_en,
            0x60 => self.pdpu_sel0,
            0x64 => self.pdpu_sel1,
            0x68 | 0x6C | 0x70 => self.af_sel,
            0xB0 => self.ds_sel0,
            0xB4 => self.ds_sel1,
            0xB8 => self.pssel,
            0xC0 => self.vssel,
            _ => {
                crate::census_reg!("gpio:Max32650Gpio", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        match offset {
            0x00 => self.en = value,
            0x04 => self.en |= value,
            0x08 => self.en &= !value,
            0x0C => self.out_en = value,
            0x10 => self.out_en |= value,
            0x14 => self.out_en &= !value,
            0x18 => self.out = value,
            0x1C => self.out |= value,
            0x20 => self.out &= !value,
            0x30 => self.in_en = value,
            0x60 => self.pdpu_sel0 = value,
            0x64 => self.pdpu_sel1 = value,
            0x68 => self.af_sel = value,
            0x6C => self.af_sel |= value,
            0x70 => self.af_sel &= !value,
            0xB0 => self.ds_sel0 = value,
            0xB4 => self.ds_sel1 = value,
            0xB8 => self.pssel = value,
            0xC0 => self.vssel = value,
            _ => {
                crate::census_reg!("gpio:Max32650Gpio", offset, "write");
            }
        }
    }
}

// ── Renesas (Dialog) DA14592 GPIO ────────────────────────────────────────────
// One block for both ports (Renode platforms/cpus/renesas-da14592.repl
// `gpio` @0x5002_0600, 0x200 bytes; register map from Renode
// `RenesasDA14_GPIO.cs`, driver use from Zephyr `drivers/gpio/gpio_smartbond.c`,
// which documents the same interleaving on DA1469x): P0_DATA @0x00,
// P1_DATA @0x04, P0/P1_SET_DATA @0x08/0x0C, P0/P1_RESET_DATA @0x10/0x14,
// Px_yy_MODE @0x18 + 4 * (16 * x + yy), GPIO_CLK_SEL @0xA0, P0/P1_WEAK_CTRL
// @0xA4/0xA8. MODE: PID [5:0] (pad function), PUPD [9:8] (0 input, 1 input
// pull-up, 2 input pull-down, 3 output), PPOD [10] (open drain). Reset MODE
// 0x200 (input with pull-down). DATA reads the pad level and a write loads
// the output latch; SET/RESET read 0 and a 1 sets/clears that latch bit.
// Renode's RESET handler ORs `~value` into the latch; Zephyr's
// `gpio_smartbond_port_clear_bits_raw` writes the mask to clear it, so the
// model clears. Assumption: PID 0 is the GPIO function (DA1469x
// HW_GPIO_FUNC_GPIO = 0; no DA1459x source checked), so PID != 0 reports AF.
// Not modelled: pad latches (CRG_TOP Px_PAD_LATCH), wake-up controller,
// peripheral routing for PID != 0, drive strength (WEAK_CTRL is stored).
#[derive(Debug, serde::Serialize)]
pub struct Da14Gpio {
    /// Output latch: bits [15:0] P0, [31:16] P1.
    out: u32,
    #[serde(skip)]
    mode: [u32; 32],
    clk_sel: u32,
    weak_ctrl: [u32; 2],
    /// Input latch (host/button injection). Not a register.
    pin_in: u32,
    /// Pins the outside world is holding. Not a register.
    #[serde(skip)]
    external: u32,
}

impl Default for Da14Gpio {
    fn default() -> Self {
        Self {
            out: 0,
            mode: [Self::MODE_RESET; 32],
            clk_sel: 0,
            weak_ctrl: [0; 2],
            pin_in: 0,
            external: 0,
        }
    }
}

impl Da14Gpio {
    const MODE_RESET: u32 = 0x200;
    const MODE_MASK: u32 = 0x73F; // PID [5:0], PUPD [9:8], PPOD [10]
    const PUPD_PULL_UP: u32 = 1;
    const PUPD_PULL_DOWN: u32 = 2;
    const PUPD_OUTPUT: u32 = 3;

    fn pupd(&self, pin: usize) -> u32 {
        (self.mode[pin] >> 8) & 3
    }

    fn mask_where(&self, f: impl Fn(usize) -> bool) -> u32 {
        (0..32).filter(|&p| f(p)).fold(0, |m, p| m | (1u32 << p))
    }

    /// Output pads that drive: push-pull always, open drain only when low.
    fn driven_mask(&self) -> u32 {
        let outputs = self.mask_where(|p| self.pupd(p) == Self::PUPD_OUTPUT);
        let open_drain = self.mask_where(|p| self.mode[p] & (1 << 10) != 0);
        outputs & !(open_drain & self.out)
    }

    fn pull_of(&self, pin: u8) -> Option<bool> {
        match self.pupd(pin as usize) {
            Self::PUPD_PULL_UP => Some(true),
            Self::PUPD_PULL_DOWN => Some(false),
            _ => None,
        }
    }

    /// The pad level: driven pads read the latch, pulled pads nothing
    /// outside holds read the rail, everything else the external level.
    fn pad_level(&self) -> u32 {
        let driven = self.driven_mask();
        let up = self.mask_where(|p| self.pupd(p) == Self::PUPD_PULL_UP);
        let down = self.mask_where(|p| self.pupd(p) == Self::PUPD_PULL_DOWN);
        let from_pull = (up | down) & !driven & !self.external;
        let from_latch = !driven & !from_pull;
        (self.out & driven) | (up & from_pull) | (self.pin_in & from_latch)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.pad_level() & 0xFFFF,
            0x04 => self.pad_level() >> 16,
            0x08..=0x14 if offset % 4 == 0 => 0, // SET / RESET read 0
            0x18..=0x94 if offset % 4 == 0 => self.mode[((offset - 0x18) / 4) as usize],
            0xA0 => self.clk_sel,
            0xA4 => self.weak_ctrl[0],
            0xA8 => self.weak_ctrl[1],
            _ => {
                crate::census_reg!("gpio:Da14Gpio", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        let v = value & 0xFFFF;
        match offset {
            0x00 => self.out = (self.out & 0xFFFF_0000) | v,
            0x04 => self.out = (self.out & 0xFFFF) | (v << 16),
            0x08 => self.out |= v,
            0x0C => self.out |= v << 16,
            0x10 => self.out &= !v,
            0x14 => self.out &= !(v << 16),
            0x18..=0x94 if offset % 4 == 0 => {
                self.mode[((offset - 0x18) / 4) as usize] = value & Self::MODE_MASK
            }
            0xA0 => self.clk_sel = value & 0x70F,
            0xA4 => self.weak_ctrl[0] = v,
            0xA8 => self.weak_ctrl[1] = v,
            _ => {
                crate::census_reg!("gpio:Da14Gpio", offset, "write");
            }
        }
    }
}

// ── Arm CMSDK AHB GPIO (CAES UT32M0R500 variant) ─────────────────────────────
// Register map: Renode `ARM_AHB_GPIO.cs` and the Frontgrade (Cobham CAES)
// application note "UT32M0R500 Enable the GPIO" (12/21/2017). DATA @0x00
// (read: pad level, write: output latch), DATAOUT @0x04, OUTENSET/CLR
// @0x10/0x14, ALTFUNCSET/CLR @0x18/0x1C, INTENSET/CLR @0x20/0x24,
// INTTYPESET/CLR @0x28/0x2C (1 edge), INTPOLSET/CLR @0x30/0x34 (1 high or
// rising), INTSTATUS/INTCLEAR @0x38 (write 1 clears), UT32 SOFTRESET @0x3C,
// PULL_ENABLE @0x40, PULL_UP_DOWN @0x44 (1 pull-up: the app note enables a
// pull-up with PinPullEnable = PinPullDirection = PIN_14), MASKLOWBYTE[256]
// @0x400 and MASKHIGHBYTE[256] @0x800 (the word index is the bit mask).
// Deviations from Renode, which follows neither point: DATA reads the pad on
// output pins too (Renode returns 0 there; the Arm CMSDK TRM samples the
// pin), and the masked byte arrays are modelled (Renode tags them; the app
// note §3.5.2 describes them). The combined IRQ output is modelled as
// `INTSTATUS & INTEN`; UT32 GPIO1's optional dedicated per-pin IRQ outputs
// are not. Also not modelled: alternate-function routing (an ALTFUNC pad
// reports AF and this port does not drive it), open drain, the PID/CID words
// at 0xFD0.. (read 0, census).
#[derive(Debug, serde::Serialize)]
pub struct CmsdkGpio {
    out: u32,
    out_en: u32,
    alt_func: u32,
    int_en: u32,
    int_type: u32,
    int_pol: u32,
    int_status: u32,
    soft_reset: u32,
    pull_en: u32,
    pull_up: u32,
    /// Input latch (host/button injection). Not a register.
    pin_in: u32,
    /// Pins the outside world is holding. Not a register.
    #[serde(skip)]
    external: u32,
}

impl CmsdkGpio {
    const PINS: u32 = 0xFFFF;

    fn with_alt_func(alt_func: u32) -> Self {
        Self {
            out: 0,
            out_en: 0,
            alt_func: alt_func & Self::PINS,
            int_en: 0,
            int_type: 0,
            int_pol: 0,
            int_status: 0,
            soft_reset: 0,
            pull_en: 0,
            pull_up: 0,
            pin_in: 0,
            external: 0,
        }
    }

    fn driven_mask(&self) -> u32 {
        self.out_en & !self.alt_func
    }

    fn pull_of(&self, pin: u8) -> Option<bool> {
        let bit = 1u32 << pin;
        (self.pull_en & bit != 0).then_some(self.pull_up & bit != 0)
    }

    /// The pad level: driven pads read the latch, pulled pads nothing
    /// outside holds read the rail, everything else the external level.
    fn pad_level(&self) -> u32 {
        let driven = self.driven_mask();
        let from_pull = self.pull_en & !driven & !self.external;
        let from_latch = !driven & !from_pull;
        ((self.out & driven) | (self.pull_up & from_pull) | (self.pin_in & from_latch)) & Self::PINS
    }

    /// Latch INTSTATUS for the pad change `old` -> `new` (app note Table 2:
    /// type 0 level, 1 edge; polarity 0 low/falling, 1 high/rising). Like
    /// Renode, a level source latches when a pad changes, not continuously.
    fn latch_interrupts(&mut self, old: u32, new: u32) {
        let changed = old ^ new;
        let active = !(new ^ self.int_pol); // level matches polarity
        let edge = self.int_type & changed & active;
        let level = !self.int_type & changed & active;
        self.int_status |= (edge | level) & Self::PINS;
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.pad_level(),
            0x04 => self.out,
            0x10 | 0x14 => self.out_en,
            0x18 | 0x1C => self.alt_func,
            0x20 | 0x24 => self.int_en,
            0x28 | 0x2C => self.int_type,
            0x30 | 0x34 => self.int_pol,
            0x38 => self.int_status,
            0x3C => self.soft_reset,
            0x40 => self.pull_en,
            0x44 => self.pull_up,
            0x400..=0x7FC if offset % 4 == 0 => self.pad_level() & ((offset as u32 - 0x400) >> 2),
            0x800..=0xBFC if offset % 4 == 0 => {
                self.pad_level() & (((offset as u32 - 0x800) >> 2) << 8)
            }
            _ => {
                crate::census_reg!("gpio:CmsdkGpio", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        let v = value & Self::PINS;
        let before = self.pad_level();
        match offset {
            0x00 | 0x04 => self.out = v,
            0x10 => self.out_en |= v,
            0x14 => self.out_en &= !v,
            0x18 => self.alt_func |= v,
            0x1C => self.alt_func &= !v,
            0x20 => self.int_en |= v,
            0x24 => self.int_en &= !v,
            0x28 => self.int_type |= v,
            0x2C => self.int_type &= !v,
            0x30 => self.int_pol |= v,
            0x34 => self.int_pol &= !v,
            0x38 => self.int_status &= !v,
            0x3C => self.soft_reset = value & 1,
            0x40 => self.pull_en = v,
            0x44 => self.pull_up = v,
            0x400..=0x7FC if offset % 4 == 0 => {
                let mask = (offset as u32 - 0x400) >> 2;
                self.out = (self.out & !mask) | (value & mask);
            }
            0x800..=0xBFC if offset % 4 == 0 => {
                let mask = ((offset as u32 - 0x800) >> 2) << 8;
                self.out = (self.out & !mask) | (value & mask);
            }
            _ => {
                crate::census_reg!("gpio:CmsdkGpio", offset, "write");
            }
        }
        let after = self.pad_level();
        self.latch_interrupts(before, after);
    }
}

#[derive(Debug, serde::Serialize)]
pub enum GpioFamily {
    Stm32F1(F1Gpio),
    Stm32V2(V2Gpio),
    Nrf52(Nrf52Gpio),
    Kinetis(KinetisGpio),
    Efr32s2(Efr32s2Gpio),
    Efm32s0(Efm32s0Gpio),
    SamPort(SamGpio),
    RaPort(RaPortGpio),
    Imxrt(ImxrtGpio),
    Lpc2xxx(Lpc2xxxGpio),
    EosS3(EosS3Gpio),
    Max32650(Max32650Gpio),
    Da14(Da14Gpio),
    Cmsdk(CmsdkGpio),
}

impl GpioFamily {
    fn read_reg(&self, offset: u64) -> u32 {
        match self {
            Self::Stm32F1(g) => g.read_reg(offset),
            Self::Stm32V2(g) => g.read_reg(offset),
            Self::Nrf52(g) => g.read_reg(offset),
            Self::Kinetis(g) => g.read_reg(offset),
            Self::Efr32s2(g) => g.read_reg(offset),
            Self::Efm32s0(g) => g.read_reg(offset),
            Self::SamPort(g) => g.read_reg(offset),
            Self::RaPort(g) => g.read_reg(offset),
            Self::Imxrt(g) => g.read_reg(offset),
            Self::Lpc2xxx(g) => g.read_reg(offset),
            Self::EosS3(g) => g.read_reg(offset),
            Self::Max32650(g) => g.read_reg(offset),
            Self::Da14(g) => g.read_reg(offset),
            Self::Cmsdk(g) => g.read_reg(offset),
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        match self {
            Self::Stm32F1(g) => g.write_reg(offset, value),
            Self::Stm32V2(g) => g.write_reg(offset, value),
            Self::Nrf52(g) => g.write_reg(offset, value),
            Self::Kinetis(g) => g.write_reg(offset, value),
            Self::Efr32s2(g) => g.write_reg(offset, value),
            Self::Efm32s0(g) => g.write_reg(offset, value),
            Self::SamPort(g) => g.write_reg(offset, value),
            Self::RaPort(g) => g.write_reg(offset, value),
            Self::Imxrt(g) => g.write_reg(offset, value),
            Self::Lpc2xxx(g) => g.write_reg(offset, value),
            Self::EosS3(g) => g.write_reg(offset, value),
            Self::Max32650(g) => g.write_reg(offset, value),
            Self::Da14(g) => g.write_reg(offset, value),
            Self::Cmsdk(g) => g.write_reg(offset, value),
        }
    }

    /// Set the level the OUTSIDE WORLD holds on `pin` — a button contact, a
    /// sensor status line, a device driving a shared bus.
    ///
    /// This writes the input latch directly instead of going through
    /// [`write_reg`](Self::write_reg), because on silicon an input register is
    /// read-only: firmware storing to IDR must be ignored, and the F1 model
    /// correctly ignores it. Routing external input through the same MMIO store
    /// therefore silently did nothing on every STM32F1 pin — a button, keypad
    /// or BUSY line attached to an F1 could be "driven" with a successful
    /// return value and never move the pin. The latch is only what the world
    /// holds; [`read_reg`] still blends it with whatever an output pin drives.
    fn set_external_input(&mut self, pin: u8, level: bool) -> bool {
        if pin >= 32 {
            return false;
        }
        let apply = |idr: &mut u32| {
            if level {
                *idr |= 1u32 << pin;
            } else {
                *idr &= !(1u32 << pin);
            }
        };
        let bit = 1u32 << pin;
        match self {
            Self::Stm32F1(g) => {
                apply(&mut g.idr);
                g.external |= bit & 0xFFFF;
            }
            Self::Stm32V2(g) => {
                apply(&mut g.idr);
                g.external |= bit & 0xFFFF;
            }
            Self::Nrf52(g) => {
                apply(&mut g.idr);
                g.external |= bit;
            }
            // Kinetis names its input latch PDIR.
            Self::Kinetis(g) => {
                apply(&mut g.pdir);
                g.external |= bit;
            }
            // Series-2 EFR32 names it DIN.
            Self::Efr32s2(g) => {
                apply(&mut g.din);
                g.external |= bit & 0xFFFF;
            }
            // Series-0 EFM32 too.
            Self::Efm32s0(g) => {
                apply(&mut g.din);
                g.external |= bit & 0xFFFF;
            }
            // SAM PORT names it IN, and it is read-only to firmware.
            Self::SamPort(g) => {
                apply(&mut g.in_latch);
                g.external |= bit;
            }
            Self::RaPort(g) => {
                if pin >= 16 {
                    return false;
                }
                if level {
                    g.pidr |= 1u16 << pin;
                } else {
                    g.pidr &= !(1u16 << pin);
                }
                g.external |= 1u16 << pin;
            }
            Self::Imxrt(g) => {
                let before = g.psr_view();
                apply(&mut g.psr);
                g.external |= bit;
                let after = g.psr_view();
                g.latch_interrupts(before, after);
            }
            Self::Lpc2xxx(g) => {
                apply(&mut g.pin_in);
                g.external |= bit;
            }
            Self::EosS3(g) => {
                if pin >= 8 {
                    return false;
                }
                apply(&mut g.pin_in);
                g.external |= bit;
            }
            Self::Max32650(g) => {
                apply(&mut g.pin_in);
                g.external |= bit;
            }
            Self::Da14(g) => {
                apply(&mut g.pin_in);
                g.external |= bit;
            }
            Self::Cmsdk(g) => {
                if pin >= 16 {
                    return false;
                }
                let before = g.pad_level();
                apply(&mut g.pin_in);
                g.external |= bit;
                let after = g.pad_level();
                g.latch_interrupts(before, after);
            }
        }
        true
    }

    /// Let go of the level [`set_external_input`](Self::set_external_input)
    /// presented on `pin`: an internal pull takes the pad again (every
    /// family applies its pull only to pads nothing outside holds). The
    /// input latch keeps its last level, which a floating input reads.
    fn release_external_input(&mut self, pin: u8) {
        if pin >= 32 {
            return;
        }
        let bit = 1u32 << pin;
        match self {
            Self::Stm32F1(g) => g.external &= !bit,
            Self::Stm32V2(g) => g.external &= !bit,
            Self::Nrf52(g) => g.external &= !bit,
            Self::Kinetis(g) => g.external &= !bit,
            Self::Efr32s2(g) => g.external &= !bit,
            Self::Efm32s0(g) => g.external &= !bit,
            Self::SamPort(g) => g.external &= !bit,
            Self::RaPort(g) => g.external &= !(bit as u16),
            Self::Imxrt(g) => {
                let before = g.psr_view();
                g.external &= !bit;
                let after = g.psr_view();
                g.latch_interrupts(before, after);
            }
            Self::Lpc2xxx(g) => g.external &= !bit,
            Self::EosS3(g) => g.external &= !bit,
            Self::Max32650(g) => g.external &= !bit,
            Self::Da14(g) => g.external &= !bit,
            Self::Cmsdk(g) => {
                let before = g.pad_level();
                g.external &= !bit;
                let after = g.pad_level();
                g.latch_interrupts(before, after);
            }
        }
    }

    /// Take the pull a pad-control block outside the GPIO block configures
    /// on `pin` ([`crate::pins::PinPort::set_config_pull`]). `false` for the
    /// families that keep their pull in their own registers.
    fn set_config_pull(&mut self, pin: u8, pull: crate::pins::Pull) -> bool {
        match self {
            Self::Kinetis(g) => g.pulls.set(pin, pull),
            Self::RaPort(g) => {
                if pin >= 16 {
                    return false;
                }
                g.pulls.set(pin, pull);
            }
            Self::Imxrt(g) => {
                let before = g.psr_view();
                g.pulls.set(pin, pull);
                let after = g.psr_view();
                g.latch_interrupts(before, after);
            }
            _ => return false,
        }
        true
    }

    /// Take PDR/PODR from a `PmnPFS` store (RA only: the same flip-flops as
    /// `PCNTR1`, see [`crate::pins::PinPort::set_config_output`]).
    fn set_config_output(&mut self, pin: u8, output: bool, high: bool) -> bool {
        let Self::RaPort(g) = self else {
            return false;
        };
        if pin >= 16 {
            return false;
        }
        let bit = 1u16 << pin;
        g.pdr = if output { g.pdr | bit } else { g.pdr & !bit };
        g.podr = if high { g.podr | bit } else { g.podr & !bit };
        true
    }

    /// Take the `PmnPFS` PMR/PSEL peripheral function (RA only, see
    /// [`crate::pins::PinPort::set_config_function`]). `true` when it changed.
    fn set_config_function(&mut self, pin: u8, function: Option<u8>) -> bool {
        let Self::RaPort(g) = self else {
            return false;
        };
        if pin >= 16 {
            return false;
        }
        let bit = 1u16 << pin;
        let before = (g.pmr & bit != 0).then_some(g.psel[usize::from(pin)]);
        match function {
            Some(psel) => {
                g.pmr |= bit;
                g.psel[usize::from(pin)] = psel;
            }
            None => g.pmr &= !bit,
        }
        before != function
    }

    /// The pull a pad-control block configures on `pin`, for the families
    /// that keep it outside (see [`Self::set_config_pull`]).
    fn config_pull(&self, pin: u8) -> crate::pins::Pull {
        match self {
            Self::Kinetis(g) => g.pulls.get(pin),
            Self::RaPort(g) => g.pulls.get(pin),
            Self::Imxrt(g) => g.pulls.get(pin),
            _ => crate::pins::Pull::None,
        }
    }

    /// Direction-aware pad level (the logic-probe truth). See
    /// [`crate::Peripheral::read_gpio_pad`]; kept on the family so the
    /// push-capture tap can read pre/post-write levels while the tap state is
    /// mutably borrowed.
    fn pad_level(&self, pin: u8) -> Option<bool> {
        if pin >= 32 {
            return None;
        }
        let bit = |reg: u32| (reg & (1u32 << pin)) != 0;
        match self {
            Self::Stm32F1(g) => {
                // CRL/CRH: 4 bits per pin — MODE!=0 is an output; CNF 10/11 on
                // an output pin hands the pad to a peripheral (AF), which this
                // model doesn't track at wire level.
                let cr = g.read_reg(if pin < 8 { 0x00 } else { 0x04 });
                let shift = ((pin % 8) * 4) as u32;
                let mode = (cr >> shift) & 0b11;
                let cnf = (cr >> (shift + 2)) & 0b11;
                if mode == 0 {
                    Some(bit(g.read_reg(0x08)))
                } else if cnf >= 0b10 {
                    None
                } else {
                    Some(bit(g.read_reg(0x0C)))
                }
            }
            Self::Stm32V2(g) => {
                // MODER: 00 input, 01 output, 10 alternate function (wire state
                // owned by the peripheral — unknown here), 11 analog.
                let mode = (g.read_reg(0x00) >> (pin * 2)) & 0b11;
                match mode {
                    0b01 => Some(bit(g.read_reg(0x14))),
                    0b10 => None,
                    _ => Some(bit(g.read_reg(0x10))),
                }
            }
            // The nRF IN read already mixes OUT-through-DIR with latched
            // inputs — it IS the pad view.
            Self::Nrf52(g) => Some(bit(g.read_reg(0x510))),
            Self::Kinetis(g) => {
                let dir = g.read_reg(0x14);
                Some(if (dir & (1u32 << pin)) != 0 {
                    bit(g.read_reg(0x00))
                } else {
                    bit(g.read_reg(0x10))
                })
            }
            // The Series-2 DIN read already mixes DOUT-through-MODE with
            // latched inputs — it IS the pad view (no AF tracking on this
            // family: the ROUTE mux is not modelled).
            Self::Efr32s2(g) => Some(bit(g.read_reg(0x14))),
            // Series 0: the pad level, also on a DISABLED pin (DIN reads 0
            // there, but a DOUT=1 pull-up still holds the pad).
            Self::Efm32s0(g) => Some(bit(g.pad_level())),
            // SAM PORT: a pad with PINCFG.PMUXEN is handed to a peripheral,
            // whose wire state this model cannot know — None, not a guess from
            // a DIR bit the port no longer owns. Every other pad reads IN,
            // which already mixes OUT-through-DIR with the latched input.
            Self::SamPort(g) => {
                if g.pmux_of(pin).is_some() {
                    None
                } else {
                    Some(bit(g.read_reg(0x20)))
                }
            }
            Self::RaPort(g) => {
                if pin >= 16 {
                    return None;
                }
                Some(if (g.pdr & (1u16 << pin)) != 0 {
                    (g.podr & (1u16 << pin)) != 0
                } else {
                    (g.pidr_view() & (1u16 << pin)) != 0
                })
            }
            Self::Imxrt(g) => Some(if (g.gdir & (1u32 << pin)) != 0 {
                bit(g.dr)
            } else {
                bit(g.psr_view())
            }),
            Self::Lpc2xxx(g) => Some(bit(g.iopin_view())),
            // Every pad is driven from IO_OUTPUT (IO_MUX not modelled).
            Self::EosS3(g) => (pin < 8).then(|| bit(g.io_output)),
            Self::Max32650(g) => Some(bit(g.pad_level())),
            Self::Da14(g) => Some(bit(g.pad_level())),
            Self::Cmsdk(g) => (pin < 16).then(|| bit(g.pad_level())),
        }
    }
}

/// A pad that the mux can hand to a timer input: STM32 `TIMx_CHn` through an
/// AF nibble (V2 ports) or the fixed F1 mapping (input-mode pad).
#[derive(Debug, Clone)]
struct CaptureRoute {
    pin: u8,
    /// AFR nibble the pad must select (V2). `None` on F1: the pad feeds the
    /// timer input whenever it is configured as a digital input.
    af: Option<u8>,
    /// Bus index of the timer.
    timer: usize,
    /// Timer input, 0 = TI1.
    ti: u8,
    /// Signal name for `gpio_routing().func`, e.g. `"TIM2_CH1"`.
    func: &'static str,
}

/// A level change on a pad routed to a timer input, drained by the bus
/// ([`crate::Peripheral::take_timer_input_edges`]) and delivered to the timer
/// at the engine cycle the pad moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerInputEdge {
    /// Bus index of the timer.
    pub timer: usize,
    /// Timer input, 0 = TI1.
    pub ti: u8,
    /// The pad level after the change.
    pub level: bool,
}

/// GPIO port — a per-family register model (see [`GpioFamily`]) plus optional
/// push-mode logic-capture instrumentation. The chip-yaml `profile` selects
/// the family; the `Peripheral` impl and the `odr_offset`/`idr_offset` bus
/// helpers dispatch to the active family.
#[derive(Debug)]
pub struct GpioPort {
    family: GpioFamily,
    /// Opt-in reset image (MODER/OSPEEDR/PUPDR/SECCFGR) for the common V2
    /// register subset; `None` keeps the historical no-reset behaviour.
    v2_reset: Option<[u32; 4]>,
    /// `Some` while the logic analyzer watches pads on this port in push mode
    /// (installed through [`crate::pins::PinPort::install_watch`]). Every
    /// register write and external input is bracketed with
    /// [`crate::pins::watch_begin`] / [`crate::pins::watch_end`]. Not snapshot
    /// state — the watch is re-armed by the frontend after a resume.
    watch: Option<crate::pins::PadWatch>,
    /// Level cells kept equal to a pad (`Peripheral::watch_pad_level`).
    pin_cells: Vec<(u8, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    /// Peripheral pad-line cells wired to this port (deduplicated), plus the
    /// pads routed to them. Installed once at config-build time; empty on buses
    /// with no AF-routed peripheral.
    pad_routes: crate::peripherals::pad_routing::PadRoutes,
    /// Offset of this port's MMIO window inside the family's register space,
    /// i.e. the SVD `addressBlock.offset`. Zero for every port whose window
    /// starts where its register map starts, which is all of them except the
    /// nRF53/nRF54 GPIO ports.
    ///
    /// Nordic describes an nRF52 GPIO port from the block start, with `OUT` at
    /// +0x504 and 0x500 of reserved space in front of it. From the nRF5340 on,
    /// the MDK and the SVD instead base a port at `OUT` (P0_S = 0x5084_2500,
    /// `OUT` at +0x004) and give it a 0x300 `addressBlock`. Same silicon, same
    /// absolute addresses — but the ports are only 0x300 apart, so a window
    /// anchored 0x500 low is necessarily 0x300 deep inside its neighbour's.
    /// That is not a fixable overlap: whichever anchor loses the router's
    /// greatest-start-wins tie-break has ALL of its registers served by the
    /// other port. Declaring the window where the vendor puts it and telling
    /// the model how far in it starts is the only arrangement in which both
    /// ports are addressable at once.
    window_offset: u64,
    /// nRF52 ONLY: the shared peripheral-side pin-claim table (see
    /// [`crate::peripherals::nrf52::pin_select`]) and this port's `PSEL.PORT`
    /// number.
    ///
    /// An STM32 pad answers "who drives me" from its own AFR nibble, so this is
    /// `None` there and costs one branch. Nordic and Silicon Labs invert it —
    /// the PERIPHERAL names the pin (`PSEL.TXD`, `GPIO_TIMERROUTE[n].CC0ROUTE`)
    /// — so the answer has to come from somewhere the port can reach, and this
    /// is it, together with this port's own port NUMBER in that family's
    /// encoding. Installed once at bus wiring time; a port that never gets one
    /// has no routes bound either, and behaves exactly as before.
    pad_claims: Option<(
        std::sync::Arc<crate::peripherals::pad_claims::PadClaims>,
        u8,
    )>,
    /// True when this port decodes the nRF54L compacted offsets. The register
    /// BEHAVIOUR is the nRF52 model's — only the addresses differ — so the
    /// family stays `Nrf52` and every `GpioFamily::Nrf52(_)` arm elsewhere
    /// keeps working. Adding a family variant instead would make each of those
    /// arms silently miss this port.
    nrf54l_offsets: bool,
    /// WCH GPIO has the F1 data/set/reset register behavior but reserves
    /// offset +0x04 and exposes only CFGLR for pins 0..7.
    wch_single_config_register: bool,
    /// Pads the mux can hand to a timer input. Empty on every port the bus
    /// did not wire for input capture, where the edge check costs one
    /// `is_empty`.
    capture_routes: Vec<CaptureRoute>,
    /// Timer-input edges recorded since the bus last drained them.
    timer_edges: Vec<TimerInputEdge>,
    /// What the outside world presents to each pad
    /// ([`crate::pins::PinPort::set_external`]): the pads it holds, and the
    /// level on each.
    externally_driven: u32,
    external_levels: u32,
    /// Outside levels that reached a pad routed to a peripheral line since
    /// the bus last collected them (see `sync_wire_input`).
    wire_edges: Vec<crate::peripherals::pad_lines::WireInputEdge>,
    /// F1 USART console gates, one per bound TX pin. Refreshed from CRL/CRH
    /// on every write. Empty on every other port.
    console_af: Vec<(u8, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    /// The block that keeps this port's pulls when the GPIO block does not
    /// (Kinetis PORTx, RA PFS, i.MX RT IOMUXC): its peripheral id and the
    /// encoding. Chip yaml `config: { pad_control: … }`.
    pad_control: Option<(String, crate::pins::PadControl)>,
    /// STM32 GPIO outputs watched by off-chip STEP/DIR twins. The port
    /// prefix encodes PA0..PH15 as 0..127; the common GPIO observer contract
    /// intentionally remains unchanged for ESP32 devices.
    stm32_observers: Vec<std::sync::Arc<dyn crate::peripherals::device::GpioObserver>>,
    stm32_port_prefix: u8,
    stm32_observer_clock: Option<crate::CycleClock>,
    /// Alternate-function edges for the same observers: one listener per
    /// (observer, pad, route), kept alive here and held weakly by the wire.
    stm32_af_listeners: Vec<std::sync::Arc<dyn crate::peripherals::pad_lines::LineListener>>,
    /// Per pin, the selector (AF nibble; F1: any AF) the pad currently holds,
    /// shared with the listeners. [`AF_NONE`] while the pad is plain GPIO.
    stm32_af_selectors: Vec<std::sync::Arc<std::sync::atomic::AtomicU32>>,
    /// `PadRoutes::route_count` the listeners were built for.
    stm32_af_routes_built: usize,
}

/// Selector value of a pad that carries no alternate function.
const AF_NONE: u32 = u32::MAX;

/// One STM32 pad as an observer sees it while the pad carries an alternate
/// function: re-evaluated from the wire on every change of any route the pad
/// can take, by the same selection rule a pad read uses.
#[derive(Debug)]
struct Stm32AfPad {
    pad: u8,
    routes: Vec<crate::peripherals::pad_routing::PinRoute>,
    selector: std::sync::Arc<std::sync::atomic::AtomicU32>,
    observer: std::sync::Arc<dyn crate::peripherals::device::GpioObserver>,
    clock: crate::CycleClock,
    /// Level last reported to the observer for this pad.
    last: std::sync::Mutex<bool>,
}

#[derive(Debug)]
struct Stm32AfEdgeListener(std::sync::Arc<Stm32AfPad>);

impl crate::peripherals::pad_lines::LineListener for Stm32AfEdgeListener {
    fn line_edge(&self, _line: usize, _level: bool, at: Option<u64>) {
        let pad = &*self.0;
        let current = pad.selector.load(std::sync::atomic::Ordering::Relaxed);
        if current == AF_NONE {
            return; // plain GPIO: the output-latch path owns this pad
        }
        // A released or unrouted alternate-function pad drives nothing the
        // off-chip device could read as high.
        let level = crate::peripherals::pad_routing::PinRoute::select(&pad.routes, Some(current))
            .map(|i| &pad.routes[i])
            .is_some_and(|r| r.cell.drives(r.line) && r.cell.level(r.line));
        let from = {
            let mut last = pad.last.lock().unwrap();
            if *last == level {
                return;
            }
            std::mem::replace(&mut *last, level)
        };
        let cycle = at.unwrap_or_else(|| pad.clock.now());
        pad.observer.on_pin_change(pad.pad, from, level, cycle);
    }
}

impl Default for GpioPort {
    fn default() -> Self {
        Self::new()
    }
}

impl GpioPort {
    /// Register an off-chip GPIO watcher only on actual STM32 GPIO ports.
    /// MMIO edge notifications preserve BSRR/ODR semantics and are inert
    /// when no consumer has subscribed.
    pub fn add_stm32_observer(
        &mut self,
        port_index: u8,
        observer: std::sync::Arc<dyn crate::peripherals::device::GpioObserver>,
        clock: crate::CycleClock,
    ) -> bool {
        if !matches!(self.family, GpioFamily::Stm32F1(_) | GpioFamily::Stm32V2(_))
            || port_index > 15
        {
            return false;
        }
        self.stm32_port_prefix = port_index * 16;
        self.stm32_observer_clock = Some(clock);
        self.stm32_observers.push(observer);
        self.stm32_af_routes_built = usize::MAX; // rebuild for the new observer
        self.sync_stm32_af_observers();
        true
    }

    /// Keep the alternate-function edge listeners equal to the pads' routing:
    /// publish each pad's current selector, and rebuild the listeners when
    /// routes were bound since they were built. A pad in alternate-function
    /// mode is driven by a peripheral, not the output latch, so its edges come
    /// from the wire the peripheral drives, not from register writes.
    fn sync_stm32_af_observers(&mut self) {
        if self.stm32_observers.is_empty() {
            return;
        }
        if self.stm32_af_selectors.is_empty() {
            self.stm32_af_selectors = (0..16)
                .map(|_| std::sync::Arc::new(std::sync::atomic::AtomicU32::new(AF_NONE)))
                .collect();
        }
        for pin in 0..16u8 {
            let selected = Self::selected_function(&self.family, self.pad_claims.as_ref(), pin);
            self.stm32_af_selectors[pin as usize].store(
                selected.unwrap_or(AF_NONE),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        let route_count = self.pad_routes.route_count();
        if self.stm32_af_routes_built == route_count {
            return;
        }
        self.stm32_af_routes_built = route_count;
        self.stm32_af_listeners.clear();
        let Some(clock) = self.stm32_observer_clock.clone() else {
            return;
        };
        for pin in 0..16u8 {
            let routes = self.pad_routes.pin_routes(pin);
            if routes.is_empty() {
                continue;
            }
            for observer in &self.stm32_observers {
                let pad = std::sync::Arc::new(Stm32AfPad {
                    pad: self.stm32_port_prefix + pin,
                    routes: routes.clone(),
                    selector: self.stm32_af_selectors[pin as usize].clone(),
                    observer: observer.clone(),
                    clock: clock.clone(),
                    last: std::sync::Mutex::new(false),
                });
                for route in &routes {
                    let listener: std::sync::Arc<dyn crate::peripherals::pad_lines::LineListener> =
                        std::sync::Arc::new(Stm32AfEdgeListener(pad.clone()));
                    route.cell.add_listener(route.line, &listener);
                    self.stm32_af_listeners.push(listener);
                }
            }
        }
    }

    #[inline]
    fn observe_stm32_output_changes(&self, before: Option<u32>) {
        let Some(before) = before else { return };
        let changed = before ^ self.read_reg(self.odr_offset());
        if changed == 0 {
            return;
        }
        let cycle = self
            .stm32_observer_clock
            .as_ref()
            .map_or(0, crate::CycleClock::now);
        for pin in 0..16u8 {
            let mask = 1u32 << pin;
            // Off-chip drivers see the GPIO pad, not a dormant output latch.
            if changed & mask == 0 || self.pad_mode(pin) != Some(GpioMode::Output) {
                continue;
            }
            let from = before & mask != 0;
            for observer in &self.stm32_observers {
                observer.on_pin_change(self.stm32_port_prefix + pin, from, !from, cycle);
            }
        }
    }

    /// The pad's [`GpioMode`], from the SAME register truth `read_gpio_pad`
    /// reads. The mode half of `gpio_routing`, without building a `func`
    /// name: co-simulation samples direction at every model boundary, and an
    /// alternate-function pad would otherwise format a string each time only
    /// to have it thrown away.
    fn pad_mode(&self, pin: u8) -> Option<GpioMode> {
        if self.wch_single_config_register && pin >= 8 {
            return None;
        }
        if pin >= 32 {
            return None;
        }
        // Mode from the SAME register truth read_gpio_pad reads.
        let mode = match &self.family {
            GpioFamily::Stm32F1(g) => {
                // CRL/CRH: 4 bits/pin. MODE==0 → input (CNF 00 = analog, else
                // digital input); MODE!=0 → output, CNF 10/11 = alternate function.
                let cr = g.read_reg(if pin < 8 { 0x00 } else { 0x04 });
                let shift = ((pin % 8) * 4) as u32;
                let m = (cr >> shift) & 0b11;
                let cnf = (cr >> (shift + 2)) & 0b11;
                if m == 0 {
                    if cnf == 0b00 {
                        GpioMode::Analog
                    } else {
                        GpioMode::Input
                    }
                } else if cnf >= 0b10 {
                    GpioMode::Af
                } else {
                    GpioMode::Output
                }
            }
            GpioFamily::Stm32V2(g) => {
                // MODER: 00 input, 01 output, 10 alternate function, 11 analog.
                match (g.read_reg(0x00) >> (pin * 2)) & 0b11 {
                    0b00 => GpioMode::Input,
                    0b01 => GpioMode::Output,
                    0b10 => GpioMode::Af,
                    _ => GpioMode::Analog,
                }
            }
            // nRF52: a plain DIR register (@0x514) — bit set = output, clear =
            // input — and no AF field anywhere at the port. The alternate
            // function is nonetheless REAL here: a peripheral whose `PSEL.*`
            // names this pad owns it, and the port's DIR/OUT are not what drives
            // it. So the AF verdict comes from the claim table, exactly as
            // `pad_level` reads its level from there. nRF52840 PS v1.11 §6.31.6
            // (p790): while the peripheral is disabled "the pins will behave as
            // regular GPIOs" — which is the `None` branch below.
            GpioFamily::Nrf52(g) => {
                if Self::selected_function(&self.family, self.pad_claims.as_ref(), pin).is_some() {
                    GpioMode::Af
                } else if (g.read_reg(0x514) & (1u32 << pin)) != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
            GpioFamily::Kinetis(g) => {
                if (g.read_reg(0x14) & (1u32 << pin)) != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
            // LPC2xxx: IODIR only. PINSEL (the function mux) is a separate
            // block this port does not see, so no AF verdict.
            GpioFamily::Lpc2xxx(g) => {
                if (g.iodir & (1u32 << pin)) != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
            // EOS S3: no direction register in this block; the IO_MUX pad
            // output enable is not modelled, so IO_OUTPUT drives every pad.
            GpioFamily::EosS3(_) => GpioMode::Output,
            // MAX32650: EN = 0 hands the pad to an alternate function
            // (AF_SEL picks which; routing not modelled), else OUT_EN.
            GpioFamily::Max32650(g) => {
                let bit = 1u32 << pin;
                if g.en & bit == 0 {
                    GpioMode::Af
                } else if g.out_en & bit != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
            // DA14: PID != 0 hands the pad to a peripheral (routing not
            // modelled); PID 0 is GPIO with PUPD = 3 the output mode.
            GpioFamily::Da14(g) => {
                let p = pin as usize;
                if g.mode[p] & 0x3F != 0 {
                    GpioMode::Af
                } else if g.pupd(p) == Da14Gpio::PUPD_OUTPUT {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
            // CMSDK: ALTFUNC hands the pad to a peripheral (routing not
            // modelled); otherwise OUTEN is the direction.
            GpioFamily::Cmsdk(g) => {
                let bit = 1u32 << pin;
                if pin >= 16 {
                    return None;
                } else if g.alt_func & bit != 0 {
                    GpioMode::Af
                } else if g.out_en & bit != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
            // Series-2 EFR32: 4-bit mode nibble per pin (MODEL/MODEH).
            // 0 DISABLED is a hi-Z pin — closest to Analog here; 1..3 are the
            // input modes; >= 4 the output modes. No AF verdict: the ROUTE
            // pin-mux lives in the GPIO block head and is not modelled, so a
            // peripheral-driven pad reports its GPIO mode (documented).
            GpioFamily::Efr32s2(g) => match g.mode_nibble(u32::from(pin)) {
                0 => GpioMode::Analog,
                0x1..=0x3 => GpioMode::Input,
                _ => GpioMode::Output,
            },
            // Series-0 EFM32: same nibble split. ROUTE is in the block head
            // (not modelled), so no AF verdict either.
            GpioFamily::Efm32s0(g) => match g.mode_nibble(u32::from(pin)) {
                0 => GpioMode::Analog,
                0x1..=0x3 => GpioMode::Input,
                _ => GpioMode::Output,
            },
            // SAM PORT: PINCFG.PMUXEN is the AF verdict and it is a REGISTER,
            // not an inference — the pad is muxed or it is not. DIR then
            // separates output from input for the pads the port still owns.
            GpioFamily::SamPort(g) => {
                if g.pmux_of(pin).is_some() {
                    GpioMode::Af
                } else if (g.read_reg(0x00) & (1u32 << pin)) != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
            GpioFamily::RaPort(g) => {
                if pin >= 16 {
                    return None;
                }
                if (g.pmr & (1u16 << pin)) != 0 {
                    GpioMode::Af
                } else if (g.pdr & (1u16 << pin)) != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
            GpioFamily::Imxrt(g) => {
                if (g.gdir & (1u32 << pin)) != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                }
            }
        };
        Some(mode)
    }

    fn from_family(family: GpioFamily) -> Self {
        Self {
            family,
            v2_reset: None,
            watch: None,
            pin_cells: Vec::new(),
            pad_routes: crate::peripherals::pad_routing::PadRoutes::new(),
            window_offset: 0,
            pad_claims: None,
            nrf54l_offsets: false,
            wch_single_config_register: false,
            capture_routes: Vec::new(),
            timer_edges: Vec::new(),
            externally_driven: 0,
            external_levels: 0,
            wire_edges: Vec::new(),
            console_af: Vec::new(),
            pad_control: None,
            stm32_observers: Vec::new(),
            stm32_port_prefix: 0,
            stm32_observer_clock: None,
            stm32_af_listeners: Vec::new(),
            stm32_af_selectors: Vec::new(),
            stm32_af_routes_built: 0,
        }
    }

    /// Return a V2 port to its configured power-on register values on node,
    /// supply and system reset (chip yaml `reset_registers: true`). External
    /// levels, pin probes and peripheral routes survive.
    pub fn with_v2_register_reset(mut self) -> Self {
        if let GpioFamily::Stm32V2(g) = &self.family {
            self.v2_reset = Some([g.moder, g.ospeedr, g.pupdr, g.seccfgr]);
        }
        self
    }

    /// Name the block that keeps this port's pulls (see
    /// [`crate::pins::PadControl`]). Config-build time.
    pub fn with_pad_control(
        mut self,
        block: impl Into<String>,
        control: crate::pins::PadControl,
    ) -> Self {
        self.pad_control = Some((block.into(), control));
        self
    }

    /// Publish this pin's alternate-function state into `gate` on every
    /// register write. The UART console reads it at transmit time.
    pub(crate) fn watch_console_af(
        &mut self,
        pin: u8,
        gate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        self.console_af.push((pin, gate));
        self.refresh_console_af();
    }

    fn refresh_console_af(&mut self) {
        if self.console_af.is_empty() {
            return;
        }
        for (pin, gate) in &self.console_af {
            let live =
                Self::selected_function(&self.family, self.pad_claims.as_ref(), *pin).is_some();
            gate.store(live, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The internal pull resistor on `pin`, as the port's own registers
    /// configure it: `Some(true)` pull-up, `Some(false)` pull-down, `None`
    /// none. Only what holds an UNDRIVEN pad is reported (an input, or a
    /// released open-drain output), so callers ask only for those pads.
    ///
    /// STM32 V2: PUPDR (01 up, 10 down), off in analog mode (RM0090 §8.3.12).
    /// STM32 F1: input mode with CNF = 10, ODR picks up (1) or down (0)
    /// (RM0008 §9.1.1, table 20). nRF52: PIN_CNF.PULL (1 down, 3 up).
    /// EFR32 series 2: INPUTPULL / INPUTPULLFILTER, DOUT picks the rail.
    /// SAM: PINCFG.PULLEN on an input, OUT picks the rail. Kinetis, RA and
    /// i.MX RT keep their pull outside the GPIO block (PORTx_PCRn, PmnPFS,
    /// IOMUXC SW_PAD_CTL); the bus hands it over
    /// ([`crate::pins::PinPort::set_config_pull`]) and it is reported here.
    fn pad_pull(&self, pin: u8) -> Option<bool> {
        if pin >= 32 {
            return None;
        }
        let bit = |word: u32| (word >> pin) & 1 != 0;
        match &self.family {
            GpioFamily::Stm32V2(g) => {
                if pin >= 16 || (g.moder >> (pin * 2)) & 0b11 == 0b11 {
                    return None;
                }
                match (g.pupdr >> (pin * 2)) & 0b11 {
                    0b01 => Some(true),
                    0b10 => Some(false),
                    _ => None,
                }
            }
            GpioFamily::Stm32F1(g) => {
                if pin >= 16 {
                    return None;
                }
                let cr = if pin < 8 { g.crl } else { g.crh };
                let nibble = (cr >> ((pin % 8) * 4)) & 0xF;
                (nibble == 0b1000).then(|| bit(g.odr))
            }
            GpioFamily::Nrf52(g) => match (g.pin_cnf[usize::from(pin)] >> 2) & 0x3 {
                1 => Some(false),
                3 => Some(true),
                _ => None,
            },
            GpioFamily::Efr32s2(g) => (pin < 16).then(|| g.pull_of(pin)).flatten(),
            GpioFamily::Efm32s0(g) => g.pull_of(pin),
            GpioFamily::SamPort(g) => {
                (g.pincfg[usize::from(pin)] & 0x4 != 0 && !bit(g.dir)).then(|| bit(g.out))
            }
            GpioFamily::Kinetis(_) | GpioFamily::RaPort(_) | GpioFamily::Imxrt(_) => {
                self.family.config_pull(pin).level()
            }
            // LPC2xxx pull resistors are not modelled.
            GpioFamily::Lpc2xxx(_) => None,
            // EOS S3 pulls are IO_MUX pad controls, not modelled.
            GpioFamily::EosS3(_) => None,
            // MAX32650: PDPU_SEL0 up / PDPU_SEL1 down, on an undriven pad.
            GpioFamily::Max32650(g) => (g.driven_mask() & (1u32 << pin) == 0)
                .then(|| g.pull_of(pin))
                .flatten(),
            // DA14: PUPD 1 up / 2 down (input modes only, so never driven).
            GpioFamily::Da14(g) => g.pull_of(pin),
            // CMSDK (UT32): PULL_ENABLE + PULL_UP_DOWN, on an undriven pad.
            GpioFamily::Cmsdk(g) => (pin < 16 && g.driven_mask() & (1u32 << pin) == 0)
                .then(|| g.pull_of(pin))
                .flatten(),
        }
    }

    /// The pad's own output stage, decoded from this port's registers only
    /// ([`crate::pins::PinPort::driver`]).
    ///
    /// STM32 V2 and F1 decode the direction, output type and alternate
    /// function from their own registers. The other families answer from the
    /// shared direction model (`pad_mode`): a push-pull output, an input, or
    /// "cannot say" for an alternate-function pad. The pull is
    /// [`pad_pull`](Self::pad_pull).
    fn pad_driver(&self, pin: u8) -> Option<crate::pins::PadDriver> {
        use crate::pins::{PadDriver, Pull};
        if pin >= crate::pins::PinPort::pin_count(self) {
            return None;
        }
        let pull = Pull::from_up(self.pad_pull(pin));
        let input = || Some(PadDriver::released(pull));
        // An output stage driving `out` (open-drain drives only a 0).
        let output =
            |out: bool, open_drain: bool| Some(PadDriver::output(out, open_drain).with_pull(pull));
        // An AF pad: a timer input is an input; a peripheral that publishes
        // its wire says what its output stage does (a push-pull line drives
        // the pad, a released open-drain line or a peripheral input does
        // not); anything else is not knowable here.
        let af = || {
            if self.capture_func(pin).is_some() {
                return input();
            }
            let (cell, line) = self.pad_routes.active_line(pin, |p| {
                Self::selected_function(&self.family, self.pad_claims.as_ref(), p)
            })?;
            if cell.drives(line) {
                Some(PadDriver::drive(cell.level(line)).with_pull(pull))
            } else {
                input()
            }
        };
        match &self.family {
            GpioFamily::Stm32V2(g) => match (g.moder >> (pin * 2)) & 0b11 {
                0b01 => output((g.odr >> pin) & 1 != 0, (g.otyper >> pin) & 1 != 0),
                0b10 => af(),
                _ => input(),
            },
            GpioFamily::Stm32F1(g) => {
                let cr = if pin < 8 { g.crl } else { g.crh };
                let shift = ((pin % 8) * 4) as u32;
                let mode = (cr >> shift) & 0b11;
                let cnf = (cr >> (shift + 2)) & 0b11;
                if mode == 0 {
                    // A timer channel input on F1 is a plain input pad.
                    input()
                } else if cnf & 0b10 != 0 {
                    af()
                } else {
                    output((g.odr >> pin) & 1 != 0, cnf & 0b01 != 0)
                }
            }
            // Silicon Labs GPIO (Series 0 and Series 2) has open-SOURCE
            // (WIREDOR) as well as open-drain (WIREDAND) stages, which
            // `output(level, open_drain)` cannot say: answer from the decoded
            // drive mask the DIN read uses.
            GpioFamily::Efr32s2(g) => {
                if (g.driven_mask() >> pin) & 1 != 0 {
                    Some(PadDriver::drive((g.dout >> pin) & 1 != 0).with_pull(pull))
                } else {
                    input()
                }
            }
            GpioFamily::Efm32s0(g) => {
                if (g.driven_mask() >> pin) & 1 != 0 {
                    Some(PadDriver::drive((g.dout >> pin) & 1 != 0).with_pull(pull))
                } else {
                    input()
                }
            }
            // DA14: PPOD (MODE bit 10) makes an output pad open drain.
            GpioFamily::Da14(g) => match self.pad_mode(pin)? {
                GpioMode::Output => output(
                    (g.out >> pin) & 1 != 0,
                    g.mode[pin as usize] & (1 << 10) != 0,
                ),
                GpioMode::Af => af(),
                _ => input(),
            },
            _ => match self.pad_mode(pin)? {
                // The remaining families model push-pull only.
                GpioMode::Output => output(self.read_gpio_output_bit(pin)?, false),
                GpioMode::Input | GpioMode::Analog => input(),
                GpioMode::Af => af(),
                GpioMode::Unknown => None,
            },
        }
    }

    /// The output latch bit of `pin` (any family).
    fn read_gpio_output_bit(&self, pin: u8) -> Option<bool> {
        crate::Peripheral::read_gpio_output(self, pin)
    }

    /// Install one timer-input route (config-build time; see
    /// [`crate::bus::SystemBus::wire_stm32_timer_capture_pads`]).
    pub(crate) fn add_timer_capture_route(
        &mut self,
        pin: u8,
        af: Option<u8>,
        timer: usize,
        ti: u8,
        func: &'static str,
    ) {
        self.capture_routes.push(CaptureRoute {
            pin,
            af,
            timer,
            ti,
            func,
        });
    }

    /// Is `route` live under the current mux registers? V2: MODER selects AF
    /// and the AFR nibble equals the route's. F1: the pad is a digital input
    /// (RM0008 §9.1.11: a timer channel input is an input-floating or pulled
    /// pad, not an AF output).
    fn capture_route_live(&self, route: &CaptureRoute) -> bool {
        match route.af {
            Some(af) => {
                Self::selected_function(&self.family, self.pad_claims.as_ref(), route.pin)
                    == Some(u32::from(af))
            }
            None => self.pad_mode(route.pin) == Some(GpioMode::Input),
        }
    }

    /// The input word timer routes watch, or 0 with no routes (no read).
    #[inline]
    fn capture_input_word(&self) -> u32 {
        if self.capture_routes.is_empty() {
            return 0;
        }
        self.read_reg(self.idr_offset())
    }

    /// Record an edge for every live timer route whose pad input moved since
    /// `before` (a [`Self::capture_input_word`] taken ahead of the change).
    fn record_timer_input_edges(&mut self, before: u32) {
        if self.capture_routes.is_empty() {
            return;
        }
        let after = self.read_reg(self.idr_offset());
        let diff = before ^ after;
        if diff == 0 {
            return;
        }
        for i in 0..self.capture_routes.len() {
            let route = self.capture_routes[i].clone();
            if (diff >> route.pin) & 1 != 0 && self.capture_route_live(&route) {
                self.timer_edges.push(TimerInputEdge {
                    timer: route.timer,
                    ti: route.ti,
                    level: (after >> route.pin) & 1 != 0,
                });
            }
        }
    }

    /// The live timer route's signal name on `pin`, for `gpio_routing`.
    fn capture_func(&self, pin: u8) -> Option<&'static str> {
        self.capture_routes
            .iter()
            .find(|r| r.pin == pin && self.capture_route_live(r))
            .map(|r| r.func)
    }

    /// Anchor this port's MMIO window `offset` bytes into its register map.
    /// See [`GpioPort::window_offset`]. Chip yaml: `config: { reg_offset: … }`.
    pub fn with_window_offset(mut self, offset: u64) -> Self {
        self.window_offset = offset;
        self
    }

    pub fn new() -> Self {
        Self::new_with_layout(GpioRegisterLayout::Stm32F1)
    }

    pub fn new_with_layout(layout: GpioRegisterLayout) -> Self {
        if layout == GpioRegisterLayout::Wch {
            let mut port = Self::from_family(GpioFamily::Stm32F1(F1Gpio::new()));
            port.wch_single_config_register = true;
            return port;
        }
        Self::from_family(match layout {
            GpioRegisterLayout::Stm32F1 => GpioFamily::Stm32F1(F1Gpio::new()),
            GpioRegisterLayout::Wch => unreachable!("handled above"),
            GpioRegisterLayout::Stm32V2 => GpioFamily::Stm32V2(V2Gpio::default()),
            GpioRegisterLayout::Nrf52 => GpioFamily::Nrf52(Nrf52Gpio::default()),
            GpioRegisterLayout::Nrf54l => {
                let mut port = Self::from_family(GpioFamily::Nrf52(Nrf52Gpio::default()));
                port.nrf54l_offsets = true;
                return port;
            }
            GpioRegisterLayout::Kinetis => GpioFamily::Kinetis(KinetisGpio::default()),
            GpioRegisterLayout::Efr32s2 => GpioFamily::Efr32s2(Efr32s2Gpio::default()),
            GpioRegisterLayout::Efm32s0 => GpioFamily::Efm32s0(Efm32s0Gpio::default()),
            GpioRegisterLayout::Efm32s1 => GpioFamily::Efm32s0(Efm32s0Gpio::series1()),
            GpioRegisterLayout::SamPort => GpioFamily::SamPort(SamGpio::default()),
            GpioRegisterLayout::RaPort => GpioFamily::RaPort(RaPortGpio::default()),
            GpioRegisterLayout::Imxrt => GpioFamily::Imxrt(ImxrtGpio::default()),
            GpioRegisterLayout::Lpc2xxx => GpioFamily::Lpc2xxx(Lpc2xxxGpio::default()),
            GpioRegisterLayout::EosS3 => GpioFamily::EosS3(EosS3Gpio::default()),
            GpioRegisterLayout::Max32650 => GpioFamily::Max32650(Max32650Gpio::default()),
            GpioRegisterLayout::Da14 => GpioFamily::Da14(Da14Gpio::default()),
            GpioRegisterLayout::Cmsdk => GpioFamily::Cmsdk(CmsdkGpio::with_alt_func(0)),
        })
    }

    /// Build a Series-2 EFR32 GPIO port with a package-specific bonded-pin
    /// count. `num_pins` is from the device package map, not the register
    /// struct's maximum 16-bit width.
    pub fn new_efr32s2(num_pins: u8) -> Self {
        Self::from_family(GpioFamily::Efr32s2(Efr32s2Gpio::with_num_pins(num_pins)))
    }

    /// Build a CMSDK AHB GPIO port whose ALTFUNC resets to `alt_func`
    /// (Renode `alternateFunctionResetValue`; UT32M0R500 GPIO2 = 0xFFFF).
    pub fn new_cmsdk(alt_func: u32) -> Self {
        Self::from_family(GpioFamily::Cmsdk(CmsdkGpio::with_alt_func(alt_func)))
    }

    /// Build an nRF52-layout GPIO port with an explicit pin count.
    /// Use this when the port has fewer than 32 physical pins (e.g. P1 = 16).
    pub fn new_nrf52(num_pins: u32) -> Self {
        Self::from_family(GpioFamily::Nrf52(Nrf52Gpio::with_num_pins(num_pins)))
    }

    /// Build an nRF54L-layout GPIO port with an explicit pin count.
    ///
    /// Port widths are NOT uniform on this family and a wrong one is silent:
    /// nRF54LM20A has P0 = 10, P1 = 32, P2 = 11, P3 = 13 (Zephyr DT `ngpios`).
    pub fn new_nrf54l(num_pins: u32) -> Self {
        let mut port = Self::from_family(GpioFamily::Nrf52(Nrf52Gpio::with_num_pins(num_pins)));
        port.nrf54l_offsets = true;
        port
    }

    /// Build a V2-layout GPIO port with explicit MODER/OSPEEDR/PUPDR reset
    /// values. On real silicon these are per-port (debug pins keep port A off
    /// the all-analog default; B carries the JTDO pull config; C..G reset to
    /// 0xFFFFFFFF analog). The chip yaml supplies them via
    /// `config: { reset_moder / reset_ospeedr / reset_pupdr }`. The generic
    /// constructor leaves U5/H5-only SECCFGR at zero; use
    /// [`Self::new_stm32v2_with_resets_and_seccfgr`] when the chip declares it.
    pub fn new_stm32v2_with_resets(moder: u32, ospeedr: u32, pupdr: u32) -> Self {
        Self::new_stm32v2_with_resets_and_seccfgr(moder, ospeedr, pupdr, 0)
    }

    /// Build a V2-layout GPIO port with silicon resets including SECCFGR.
    /// U5/H5 chip descriptions opt in with `reset_seccfgr: 0xFFFF`; other
    /// STM32 V2 parts leave the reserved 0x30 word at zero.
    pub fn new_stm32v2_with_resets_and_seccfgr(
        moder: u32,
        ospeedr: u32,
        pupdr: u32,
        seccfgr: u32,
    ) -> Self {
        Self::from_family(GpioFamily::Stm32V2(V2Gpio {
            moder,
            ospeedr,
            pupdr,
            seccfgr,
            ..Default::default()
        }))
    }

    /// Window-relative offset -> family register offset. The only place the
    /// two coordinate systems meet; every `Peripheral` entry point below goes
    /// through here, so a port with a non-zero window offset cannot be reached
    /// by one path and missed by another.
    fn read_reg(&self, offset: u64) -> u32 {
        let offset = self.translate(offset) + self.window_offset;
        if self.wch_single_config_register && offset == 0x04 {
            return 0;
        }
        let value = self.family.read_reg(offset);
        if let GpioFamily::Nrf52(g) = &self.family {
            if offset == 0x510 {
                return self.nrf52_in_with_claims(g, value);
            }
        }
        if self.wch_single_config_register
            || self.pad_routes.is_empty()
            || !matches!(
                (&self.family, offset),
                (GpioFamily::Stm32F1(_), 0x08) | (GpioFamily::Stm32V2(_), 0x10)
            )
        {
            return value;
        }
        self.stm32_af_input_word(value)
    }

    /// nRF52 IN with the pads a peripheral has claimed (GPIOTE Task mode,
    /// UARTE TXD, PWM OUT, ...) reading the level that peripheral drives.
    ///
    /// `Nrf52Gpio::effective_in` reads OUT for a DIR = output pin, which is
    /// the pad level only while the GPIO block itself drives it. A claimed pad
    /// is driven by its peripheral whatever DIR/OUT say (nRF52840 PS, GPIOTE
    /// "Task mode": the task drives the pin, OUT is untouched), and IN samples
    /// the pad through the input buffer (GPIO pin configuration). So a GPIOTE
    /// Task pin left as a GPIO output with its input buffer connected reads
    /// its GPIOTE level in IN.
    ///
    /// Only pins with PIN_CNF.INPUT = Connect (bit 1 clear) are overlaid, and
    /// only DIR = output ones: a DIR = input claimed pin already reads the
    /// per-pin latch GPIOTE writes (`NRF52_GPIO_PAD_LATCH`). PIN_CNF.INPUT =
    /// Disconnect is otherwise not modelled (IN still reads OUT there), so
    /// this changes nothing for those pins.
    fn nrf52_in_with_claims(&self, g: &Nrf52Gpio, value: u32) -> u32 {
        if self.pad_routes.is_empty() || self.pad_claims.is_none() {
            return value;
        }
        let mut value = value;
        let mut candidates = g.dir & g.pin_mask();
        while candidates != 0 {
            let pin = candidates.trailing_zeros() as u8;
            candidates &= candidates - 1;
            if g.pin_cnf[pin as usize] & 0b10 != 0 {
                continue;
            }
            let Some((cell, line)) = self.pad_routes.active_line(pin, |p| {
                Self::selected_function(&self.family, self.pad_claims.as_ref(), p)
            }) else {
                continue;
            };
            if !cell.drives(line) {
                continue;
            }
            let bit = 1u32 << pin;
            if cell.level(line) {
                value |= bit;
            } else {
                value &= !bit;
            }
        }
        value
    }

    /// STM32 IDR samples the pad even while its mux selects a peripheral.
    /// Only an active output replaces the family's input/pull resolution;
    /// released open-drain and input lines retain that existing resolution.
    /// Do not call `pad_level` here: its input fallback reads IDR itself.
    fn stm32_af_input_word(&self, mut value: u32) -> u32 {
        for pin in 0..16u8 {
            let Some((cell, line)) = self.pad_routes.active_line(pin, |p| {
                Self::selected_function(&self.family, self.pad_claims.as_ref(), p)
            }) else {
                continue;
            };
            if cell.drives(line) {
                let bit = 1u32 << pin;
                value = (value & !bit) | (u32::from(cell.level(line)) << pin);
            }
        }
        value
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        let translated = self.translate(offset);
        let offset = translated + self.window_offset;
        if self.wch_single_config_register && offset == 0x04 {
            return;
        }
        self.family.write_reg(offset, value);
    }

    /// nRF54L window offset -> the nRF52 model's register offset.
    ///
    /// Piecewise, because the blocks did not all move by the same amount:
    /// OUT..DIRCLR (and the reserved word at 0x01C) moved by 0x504, DETECTMODE
    /// (0x024) by 0x500, and PIN_CNF by 0x680. LATCH (0x020) is deliberately
    /// NOT translated: the nRF52 model has no latch, and the old wide arm sent
    /// it onto DETECTMODE, so a latch write silently reconfigured the detect
    /// mode. It falls to `other` and reaches the model's own census counter
    /// rather than being folded onto a real register.
    fn translate(&self, offset: u64) -> u64 {
        if !self.nrf54l_offsets {
            return offset;
        }
        match offset {
            0x000..=0x01C => offset + 0x504,
            0x024 => offset + 0x500,
            0x080..=0x0FC => offset + 0x680,
            other => other,
        }
    }

    /// Register offset of the output data register (ODR) for this family,
    /// relative to the port's MMIO window (so `base + odr_offset()` is an
    /// address the bus can route).
    /// Used by the bus to resolve a display's D/C line to a concrete address.
    pub fn odr_offset(&self) -> u64 {
        let family: u64 = match &self.family {
            GpioFamily::Stm32F1(_) => 0x0C,
            GpioFamily::Stm32V2(_) => 0x14,
            GpioFamily::Nrf52(_) if self.nrf54l_offsets => 0x000,
            GpioFamily::Nrf52(_) => 0x504,
            GpioFamily::Kinetis(_) => 0x00,
            GpioFamily::Efr32s2(_) => 0x10, // DOUT
            GpioFamily::Efm32s0(_) => 0x0C, // DOUT
            GpioFamily::SamPort(_) => 0x10, // OUT
            // PCNTR1 holds PODR in [31:16]; consumers sample bit (pin+16).
            GpioFamily::RaPort(_) => 0x00,
            GpioFamily::Imxrt(_) => 0x00,    // DR
            GpioFamily::Lpc2xxx(_) => 0x04,  // IOSET reads the output latch
            GpioFamily::EosS3(_) => 0x04,    // IO_OUTPUT
            GpioFamily::Max32650(_) => 0x18, // OUT
            // P0_DATA; a P1 pad is one word up (see `data_word_of`).
            GpioFamily::Da14(_) => 0x00,
            GpioFamily::Cmsdk(_) => 0x04, // DATAOUT
        };
        family.saturating_sub(self.window_offset)
    }

    /// Register offset of the input data register (IDR) for this family,
    /// relative to the port's MMIO window (see [`GpioPort::odr_offset`]).
    /// Used by the bus to resolve a sensor's input line (e.g. HC-SR04 ECHO).
    pub fn idr_offset(&self) -> u64 {
        let family: u64 = match &self.family {
            GpioFamily::Stm32F1(_) => 0x08,
            GpioFamily::Stm32V2(_) => 0x10,
            GpioFamily::Nrf52(_) if self.nrf54l_offsets => 0x00C,
            GpioFamily::Nrf52(_) => 0x510,
            GpioFamily::Kinetis(_) => 0x10,
            GpioFamily::Efr32s2(_) => 0x14,  // DIN
            GpioFamily::Efm32s0(_) => 0x1C,  // DIN
            GpioFamily::SamPort(_) => 0x20,  // IN
            GpioFamily::RaPort(_) => 0x04,   // PCNTR2 PIDR[15:0]
            GpioFamily::Imxrt(_) => 0x08,    // PSR
            GpioFamily::Lpc2xxx(_) => 0x00,  // IOPIN
            GpioFamily::EosS3(_) => 0x00,    // IO_INPUT
            GpioFamily::Max32650(_) => 0x24, // IN
            GpioFamily::Da14(_) => 0x00,     // P0_DATA (see odr_offset)
            GpioFamily::Cmsdk(_) => 0x00,    // DATA
        };
        family.saturating_sub(self.window_offset)
    }

    /// The data word and bit that hold `pin`, given this port's ODR or IDR
    /// offset. One word per port everywhere except DA14, whose single block
    /// keeps P1 (pads 16..31) in the word after P0's.
    pub fn data_word_of(&self, offset: u64, pin: u8) -> (u64, u8) {
        match self.family {
            GpioFamily::Da14(_) if pin >= 16 => (offset + 4, pin - 16),
            _ => (offset, pin),
        }
    }

    /// Register layout of this port (used by the SPI pad-wiring helper to
    /// select the matching AF table).
    /// How far into its register map this port's MMIO window starts. See
    /// [`GpioPort::window_offset`].
    ///
    /// Read by `SystemBus::wire_nrf52_pads` alongside the mapped address.
    /// nRF53/nRF54 ports and the compact nRF52833 P1 window all declare
    /// `reg_offset: 0x500`; the offset itself cannot identify the PSEL encoding.
    /// The nRF52833 window uses nRF52 routing, while nRF53/nRF54 offset windows
    /// remain unwired until their distinct PSEL encoding is supported.
    pub(crate) fn window_offset(&self) -> u64 {
        self.window_offset
    }

    /// Hand this port the shared pad-claim table and tell it which port NUMBER
    /// it is in the muxing family's own encoding — `PSEL.PORT` on Nordic,
    /// `CCnROUTE.PORT` on EFR32. Config-build time only; see
    /// [`GpioPort::pad_claims`].
    pub(crate) fn set_pad_claims(
        &mut self,
        claims: std::sync::Arc<crate::peripherals::pad_claims::PadClaims>,
        port: u8,
    ) {
        self.pad_claims = Some((claims, port));
        self.publish_open_drain();
    }

    /// Copy this port's open-drain (WIREDAND*) pads into the shared claim
    /// table, where a routed EFR32 I2C checks its two wires before it lets a
    /// transfer reach a device. Series 2 only; every other port returns at
    /// the first branch.
    fn publish_open_drain(&self) {
        let (Some((claims, port)), GpioFamily::Efr32s2(g)) = (&self.pad_claims, &self.family)
        else {
            return;
        };
        for pin in 0..16u8 {
            claims.set_open_drain(*port, pin, (g.cached_wired_and >> pin) & 1 != 0);
        }
    }

    pub(crate) fn register_layout(&self) -> GpioRegisterLayout {
        match &self.family {
            // A WCH port reuses the F1 engine but is a different chip. Reported
            // as `Stm32F1`, it picked up the STM32F103 pad tables in
            // `bus::attach`: CH32V003 USART1 got bound to PA9 (an F103 pad that
            // part does not bond), so its console gate never opened.
            GpioFamily::Stm32F1(_) if self.wch_single_config_register => GpioRegisterLayout::Wch,
            GpioFamily::Stm32F1(_) => GpioRegisterLayout::Stm32F1,
            GpioFamily::Stm32V2(_) => GpioRegisterLayout::Stm32V2,
            // Reported as its own layout, which is what keeps
            // `wire_nrf52_pads` off this port: that engine's PSEL decode is
            // verified on the nRF52840 only.
            GpioFamily::Nrf52(_) if self.nrf54l_offsets => GpioRegisterLayout::Nrf54l,
            GpioFamily::Nrf52(_) => GpioRegisterLayout::Nrf52,
            GpioFamily::Kinetis(_) => GpioRegisterLayout::Kinetis,
            GpioFamily::Efr32s2(_) => GpioRegisterLayout::Efr32s2,
            GpioFamily::Efm32s0(g) if g.series1 => GpioRegisterLayout::Efm32s1,
            GpioFamily::Efm32s0(_) => GpioRegisterLayout::Efm32s0,
            GpioFamily::SamPort(_) => GpioRegisterLayout::SamPort,
            GpioFamily::RaPort(_) => GpioRegisterLayout::RaPort,
            GpioFamily::Imxrt(_) => GpioRegisterLayout::Imxrt,
            GpioFamily::Lpc2xxx(_) => GpioRegisterLayout::Lpc2xxx,
            GpioFamily::EosS3(_) => GpioRegisterLayout::EosS3,
            GpioFamily::Max32650(_) => GpioRegisterLayout::Max32650,
            GpioFamily::Da14(_) => GpioRegisterLayout::Da14,
            GpioFamily::Cmsdk(_) => GpioRegisterLayout::Cmsdk,
        }
    }

    /// Install one AF pad route (config-build time; see
    /// [`crate::bus::SystemBus::wire_stm32_spi_pads`]).
    ///
    /// `line` indexes `cell`'s lines — for SPI that is `SpiSignal as usize`,
    /// for I²C the SCL/SDA order the controller declared. `af` is the AFR
    /// nibble the pad must select on V2 ports, or `None` on F1 whose mapping is
    /// fixed. Everything past this call is the shared seam's
    /// ([`crate::peripherals::pad_routing`]).
    pub(crate) fn add_pad_route(
        &mut self,
        cell: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
        pin: u8,
        af: Option<u8>,
        line: usize,
        func: &'static str,
    ) {
        self.add_pad_route_selector(cell, pin, af.map(u32::from), line, func);
    }

    /// Install one pad route against a full-width selector.
    ///
    /// [`add_pad_route`](Self::add_pad_route) narrows to an AF NIBBLE because
    /// that is all an STM32 pad can select. The nRF52 selector is not a
    /// register field at all — it is a claim token minted by
    /// `SystemBus::wire_nrf52_pads`, one per (peripheral instance, signal), so
    /// it needs the whole `u32`. Both land in the same
    /// [`PadRoutes`](crate::peripherals::pad_routing) binding; only the width
    /// of the value differs.
    pub(crate) fn add_pad_route_selector(
        &mut self,
        cell: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
        pin: u8,
        selector: Option<u32>,
        line: usize,
        func: &'static str,
    ) {
        self.pad_routes.bind(cell, pin, selector, line, func);
    }

    /// Every signal name bound to this port's pads, live or not — the
    /// bus-visibility reporting seam. See
    /// [`crate::peripherals::pad_routing::PadRoutes::bound_functions`] for why
    /// this is the static question and `func()` is the live one.
    pub(crate) fn bound_pad_functions(&self) -> Vec<&'static str> {
        self.pad_routes.bound_functions()
    }

    /// The alternate function `pin` currently selects, decoded from this
    /// family's own registers — the selector the shared routing seam resolves
    /// bindings against.
    ///
    /// V2: `MODER` must select AF, and the answer is the `AFRL`/`AFRH` nibble.
    /// F1: the pad is an AF output when `MODE != 0` and `CNF >= 0b10`; the
    /// mapping is fixed so the value carries no information and any bound route
    /// matches. F1 MISO — an input-mode pad on real silicon — is intentionally
    /// NOT routed, so a plain GPIO input on that pin never silently reads the
    /// SPI wire.
    ///
    /// ⚠️ "Fixed" means AFIO REMAP IS NOT CONSULTED, which is a narrower claim
    /// than "AFIO is not modelled". [`crate::peripherals::afio::Afio`] does
    /// model `MAPR`: it stores bits [15:0] and reads them back, silicon-checked
    /// on the bench F103. Nothing DECODES them. This function reads CRL/CRH and
    /// nothing else, so a route bound to a remap-only pad would be live the
    /// moment firmware made that pad any alternate-function output — including
    /// for its own default function. That is why the F1 tables in
    /// `SystemBus::wire_stm32_i2c_pads` and `wire_stm32_uart_pads` bind
    /// DEFAULT-column pads only, and a remapped F103 bus is dark rather than
    /// wrong. Closing that gap means feeding `MAPR` in here as a second
    /// selector input.
    ///
    /// nRF52: the port HAS no such register — Nordic muxes at the peripheral,
    /// which names its pin in `PSEL.*`. The answer therefore comes from the
    /// shared claim table the peripherals publish into
    /// ([`crate::peripherals::nrf52::pin_select`]), and the "selector" is a
    /// claim token rather than a decoded register field. Same shape, opposite
    /// direction; [`PadRoutes`](crate::peripherals::pad_routing) cannot tell.
    fn selected_function(
        family: &GpioFamily,
        pad_claims: Option<&(
            std::sync::Arc<crate::peripherals::pad_claims::PadClaims>,
            u8,
        )>,
        pin: u8,
    ) -> Option<u32> {
        match family {
            // Nordic and EFR32 Series 2 answer the same way and for the same
            // reason: the port has no mux register at all, so the selector is
            // a claim token a peripheral published — `PSEL.*` on Nordic,
            // `GPIO_TIMERROUTE[n].CCnROUTE` on EFR32. Same shape, opposite
            // direction from an AFR nibble; `PadRoutes` cannot tell.
            GpioFamily::Nrf52(_) | GpioFamily::Efr32s2(_) => {
                let (claims, port) = pad_claims?;
                claims.selector(*port, pin)
            }
            GpioFamily::Stm32V2(g) => {
                if (g.read_reg(0x00) >> (pin * 2)) & 0b11 != 0b10 {
                    return None;
                }
                let (afr_off, sh) = if pin < 8 {
                    (0x20, (pin * 4) as u32)
                } else {
                    (0x24, ((pin - 8) * 4) as u32)
                };
                Some((g.read_reg(afr_off) >> sh) & 0xF)
            }
            GpioFamily::Stm32F1(g) => {
                let cr = g.read_reg(if pin < 8 { 0x00 } else { 0x04 });
                let shift = ((pin % 8) * 4) as u32;
                let mode = (cr >> shift) & 0b11;
                let cnf = (cr >> (shift + 2)) & 0b11;
                (mode != 0 && cnf >= 0b10).then_some(0)
            }
            // SAM PORT: PINCFG.PMUXEN hands the pad to the PMUX function
            // (A = 0 .. N = 13); only pads with a bound route ever ask.
            GpioFamily::SamPort(g) => g.pmux_of(pin).map(u32::from),
            // RA: `PmnPFS.PMR` hands the pad to the peripheral PSEL names.
            GpioFamily::RaPort(g) => {
                (pin < 16 && g.pmr & (1 << pin) != 0).then(|| u32::from(g.psel[usize::from(pin)]))
            }
            _ => None,
        }
    }

    /// Direction-aware pad level — the single truth `read_gpio_pad` and the
    /// push-capture tap both read. Pads whose MODER/AFR (or F1 CNF) route an
    /// alternate function report the live wire level from the shared
    /// [`PadLines`](crate::peripherals::pad_lines::PadLines) cell the owning
    /// peripheral publishes into; every other pad falls back to the family
    /// register truth.
    fn pad_level(&self, pin: u8) -> Option<bool> {
        if self.wch_single_config_register && pin >= 8 {
            return None;
        }
        if let Some((cell, line)) = self.pad_routes.active_line(pin, |p| {
            Self::selected_function(&self.family, self.pad_claims.as_ref(), p)
        }) {
            // A line the peripheral does not drive (released open-drain, an
            // input) reads what the outside holds on the pad.
            if pin < 32 && !cell.drives(line) && (self.externally_driven >> pin) & 1 != 0 {
                return Some((self.external_levels >> pin) & 1 != 0);
            }
            return Some(cell.level(line));
        }
        // An AF pad the mux hands to a timer INPUT is an input: a probe on it
        // sees what the outside world holds there (HC-SR04 ECHO on TIM2_CH1),
        // not "unknown AF wire".
        if !self.capture_routes.is_empty() && self.capture_func(pin).is_some() {
            return Some((self.read_reg(self.idr_offset()) >> pin) & 1 != 0);
        }
        // A released open-drain output (latch 1) the outside world holds reads
        // the wire, as the input register does (`pins::resolve`). With
        // nothing outside it keeps reading its latch, standing in for the
        // board pull-up a bare model has no other source for.
        if pin < 32
            && (self.externally_driven >> pin) & 1 != 0
            && self.pad_mode(pin) == Some(GpioMode::Output)
            && self
                .pad_driver(pin)
                .is_some_and(|d| d.out == crate::pins::Out::Off)
        {
            return Some((self.read_reg(self.idr_offset()) >> pin) & 1 != 0);
        }
        self.family.pad_level(pin)
    }

    /// Keep every [`watch_pad_level`](crate::Peripheral::watch_pad_level)
    /// cell equal to its pad after a mutation.
    #[inline]
    fn sync_pin_cells(&self) {
        for (pin, cell) in &self.pin_cells {
            if let Some(level) = self.pad_level(*pin) {
                cell.store(level, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Run a pad mutation bracketed for push capture, then publish the pad
    /// levels to the watching cells.
    #[inline]
    fn mutate_pads<R>(&mut self, mutate: impl FnOnce(&mut Self) -> R) -> R {
        crate::pins::watch_begin(self);
        let r = mutate(self);
        crate::pins::watch_end(self);
        self.sync_pin_cells();
        r
    }

    /// Re-register watched pads with the wires that drive them, so a pad that
    /// changed hands keeps pushing edges from the correct source.
    fn sync_pad_line_taps(&mut self) {
        if self.pad_routes.is_empty() {
            return;
        }
        let Some(watch) = self.watch.take() else {
            return;
        };
        // `family` is borrowed by the closure while `pad_routes` is borrowed
        // mutably; split the borrow by moving the routes out for the call.
        let mut routes = std::mem::take(&mut self.pad_routes);
        routes.sync_taps(watch.tap(), watch.pairs(), |pin| {
            Self::selected_function(&self.family, self.pad_claims.as_ref(), pin)
        });
        self.pad_routes = routes;
        self.watch = Some(watch);
    }
}

impl GpioPort {
    /// Hand the level the outside holds on `pin` to the peripheral line the
    /// pad is routed to, if any, and remember the edge for the bus to
    /// deliver (`Peripheral::take_wire_input_edges`).
    fn sync_wire_input(&mut self, pin: u8) {
        if self.pad_routes.is_empty() || pin >= 32 || (self.externally_driven >> pin) & 1 == 0 {
            return;
        }
        let level = (self.external_levels >> pin) & 1 != 0;
        let edge = self
            .pad_routes
            .active_line(pin, |p| {
                Self::selected_function(&self.family, self.pad_claims.as_ref(), p)
            })
            .and_then(|(cell, line)| {
                cell.set_input(line, level)
                    .then(|| crate::peripherals::pad_lines::WireInputEdge {
                        cell: cell.clone(),
                        line,
                        level,
                    })
            });
        if let Some(edge) = edge {
            self.wire_edges.push(edge);
        }
    }

    /// After a register write: a pad that just became routed to a peripheral
    /// line hands it the level the outside already holds there.
    #[inline]
    fn sync_wire_inputs(&mut self) {
        if self.pad_routes.is_empty() || self.externally_driven == 0 {
            return;
        }
        let mut pins = self.externally_driven;
        while pins != 0 {
            let pin = pins.trailing_zeros() as u8;
            pins &= pins - 1;
            self.sync_wire_input(pin);
        }
    }
}

impl crate::pins::PinPort for GpioPort {
    fn port_name_prefix(&self) -> &'static str {
        match self.family {
            GpioFamily::SamPort(_) => "port",
            _ => "gpio",
        }
    }

    fn port_id(&self, name: &str) -> Option<crate::pins::PortId> {
        match self.family {
            // RA ports are numbered: `port0` .. `portb`.
            GpioFamily::RaPort(_) => crate::pins::PortId::from_hex_numbered_name(name, "port"),
            _ => crate::pins::PortId::from_prefixed_name(name, self.port_name_prefix()),
        }
    }

    fn pin_count(&self) -> u8 {
        if self.wch_single_config_register {
            return 8;
        }
        match &self.family {
            GpioFamily::Stm32F1(_)
            | GpioFamily::Stm32V2(_)
            | GpioFamily::RaPort(_)
            | GpioFamily::Efm32s0(_) => 16,
            GpioFamily::Efr32s2(g) => g.num_pins,
            GpioFamily::EosS3(_) => 8,
            GpioFamily::Nrf52(g) => g.num_pins.min(32) as u8,
            _ => 32,
        }
    }

    fn driver(&self, pin: u8) -> Option<crate::pins::PadDriver> {
        self.pad_driver(pin)
    }

    fn external(&self, pin: u8) -> crate::pins::External {
        if pin < 32 && (self.externally_driven >> pin) & 1 != 0 {
            crate::pins::External::Level((self.external_levels >> pin) & 1 != 0)
        } else {
            crate::pins::External::Released
        }
    }

    /// A level lands in the family's input latch (see
    /// `GpioFamily::set_external_input`); releasing hands the pad back to
    /// its pull (V2 `PUPDR`, nRF `PIN_CNF.PULL`), and otherwise leaves the
    /// latch at the last level, as a floating input keeps reading it.
    fn set_external(
        &mut self,
        pin: u8,
        ext: crate::pins::External,
    ) -> Option<crate::pins::InputChange> {
        if pin >= self.pin_count() {
            return None;
        }
        let before = crate::Peripheral::read_gpio_input(self, pin)?;
        let capture_before = self.capture_input_word();
        let ok = self.mutate_pads(|s| match ext {
            crate::pins::External::Level(level) => {
                let ok = s.family.set_external_input(pin, level);
                if ok {
                    s.externally_driven |= 1 << pin;
                    if level {
                        s.external_levels |= 1 << pin;
                    } else {
                        s.external_levels &= !(1 << pin);
                    }
                }
                ok
            }
            crate::pins::External::Released => {
                s.family.release_external_input(pin);
                s.externally_driven &= !(1 << pin);
                true
            }
        });
        if ok {
            self.sync_wire_input(pin);
        }
        self.record_timer_input_edges(capture_before);
        let after = crate::Peripheral::read_gpio_input(self, pin)?;
        ok.then_some(crate::pins::InputChange { before, after })
    }

    fn input(&self, pin: u8) -> Option<bool> {
        crate::Peripheral::read_gpio_input(self, pin)
    }

    /// The family's direction-aware probe level (`pad_level`): an output
    /// reads its latch, a routed pad its peripheral's wire, an input the
    /// input register. It agrees with [`crate::pins::resolve`] wherever the
    /// driver decides the pad; it differs for an STM32 open-drain output
    /// holding a 1, which reads its latch as before.
    fn level(&self, pin: u8) -> Option<bool> {
        if pin >= self.pin_count() {
            return None;
        }
        self.pad_level(pin)
    }

    fn join_wire(&mut self, pin: u8) {
        if pin < 32 {
            // Every peripheral line this pad can carry now shares a wire with
            // other chips.
            self.pad_routes.mark_on_net(pin);
            // A family whose peripherals name their pads (nRF `PSEL`) asks
            // per pad, through the claim table.
            if let Some((claims, port)) = &self.pad_claims {
                claims.mark_on_net(*port, pin);
            }
        }
    }

    fn install_watch(&mut self, watch: Option<crate::pins::PadWatch>) -> bool {
        match watch {
            None => {
                self.watch = None;
                self.pad_routes.clear_taps();
            }
            Some(watch) => {
                self.watch = Some(watch);
                // Seeded stale so the sync below always installs the current
                // routing into every wired line cell.
                self.pad_routes.invalidate_registrations();
                self.sync_pad_line_taps();
            }
        }
        true
    }

    fn take_watch(&mut self) -> Option<crate::pins::PadWatch> {
        self.watch.take()
    }

    fn put_watch(&mut self, watch: crate::pins::PadWatch) {
        self.watch = Some(watch);
    }

    fn routes_changed(&mut self) {
        self.sync_pad_line_taps();
        // A pad that just became routed to a peripheral line hands it the
        // level the outside already holds there.
        self.sync_wire_inputs();
    }

    fn pad_control(&self) -> Option<(&str, crate::pins::PadControl)> {
        self.pad_control
            .as_ref()
            .map(|(block, control)| (block.as_str(), *control))
    }

    /// Kinetis, RA and i.MX RT take the pull their pad-control block
    /// configures; the other families keep theirs in their own registers.
    /// The caller brackets for push capture; the watching level cells are
    /// brought up to date here.
    fn set_config_pull(&mut self, pin: u8, pull: crate::pins::Pull) -> bool {
        if pin >= self.pin_count() {
            return false;
        }
        let taken = self.family.set_config_pull(pin, pull);
        if taken {
            self.sync_pin_cells();
        }
        taken
    }

    /// RA ports take PDR/PODR from their `PmnPFS` stores; the others ignore it.
    fn set_config_output(&mut self, pin: u8, output: bool, high: bool) -> bool {
        if pin >= self.pin_count() {
            return false;
        }
        let taken = self.family.set_config_output(pin, output, high);
        if taken {
            self.sync_pin_cells();
        }
        taken
    }

    /// RA ports take the `PmnPFS` PMR/PSEL function; the others ignore it.
    fn set_config_function(&mut self, pin: u8, function: Option<u8>) -> bool {
        if pin >= self.pin_count() {
            return false;
        }
        let changed = self.family.set_config_function(pin, function);
        if changed {
            self.sync_pad_line_taps();
            self.sync_pin_cells();
        }
        changed
    }
}

impl GpioPort {
    /// RA4/RA6 ports: the 16-bit PCNTRn aliases in FSP `R7FA6M5BH.h` order
    /// (PODR at +0x0, PDR at +0x2, ...; see [`RaPortGpio`]). Other layouts
    /// ignore it.
    pub fn with_ra_swapped_half_aliases(mut self) -> Self {
        if let GpioFamily::RaPort(g) = &mut self.family {
            g.swapped_halves = true;
        }
        self
    }

    /// Where a byte (or a byte of a 16-bit access) at `offset` lands in the
    /// 32-bit register file: the other half of the word on a RA4/RA6 port.
    fn sub_word_offset(&self, offset: u64) -> u64 {
        match &self.family {
            GpioFamily::RaPort(g) if g.swapped_halves => offset ^ 2,
            _ => offset,
        }
    }
}

impl crate::Peripheral for GpioPort {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    fn is_stm32_gpio_port(&self) -> bool {
        matches!(
            &self.family,
            GpioFamily::Stm32F1(_) | GpioFamily::Stm32V2(_)
        )
    }

    fn register_stm32_gpio_observer(
        &mut self,
        port_index: u8,
        observer: std::sync::Arc<dyn crate::peripherals::device::GpioObserver>,
        clock: crate::CycleClock,
    ) -> bool {
        self.add_stm32_observer(port_index, observer, clock)
    }

    fn on_node_reset(&mut self) {
        if self.v2_reset.is_some() {
            self.on_system_reset();
        }
    }

    fn on_supply_reset(&mut self, _cause: crate::power::SupplyResetCause) {
        self.on_node_reset();
    }

    fn on_system_reset(&mut self) {
        let v2_reset = self.v2_reset;
        // Restore the register file while retaining levels held by the world.
        match &mut self.family {
            GpioFamily::Stm32V2(g) => {
                let Some([moder, ospeedr, pupdr, seccfgr]) = v2_reset else {
                    return;
                };
                let (idr, external) = (g.idr & g.external, g.external);
                *g = V2Gpio {
                    moder,
                    ospeedr,
                    pupdr,
                    seccfgr,
                    idr,
                    external,
                    ..Default::default()
                };
                self.timer_edges.clear();
                self.wire_edges.clear();
            }
            GpioFamily::SamPort(g) => {
                let (external, in_latch) = (g.external, g.in_latch);
                *g = SamGpio::default();
                g.external = external;
                g.in_latch = in_latch;
            }
            GpioFamily::Stm32F1(g) if !self.wch_single_config_register => {
                let (external, idr) = (g.external, g.idr & g.external);
                *g = F1Gpio::new();
                g.external = external;
                g.idr = idr;
            }
            _ => return,
        }
        self.sync_pad_line_taps();
        self.sync_pin_cells();
        self.sync_stm32_af_observers();
    }
    /// Not in the per-cycle walk: this model overrides neither `tick()` nor
    /// `tick_elapsed()`, so every visit ran the default no-op and returned a
    /// default `PeripheralTickResult`. Skipping it removes dispatch, never an
    /// effect — byte-identical by construction.
    ///
    /// Safe against the "sleeps and never wakes" trap: the bus calls
    /// `refresh_legacy_tick_index()` on every MMIO write, so if this model ever
    /// gains a tick and a state-dependent condition, a firmware write re-arms it.
    fn legacy_tick_active(&self) -> bool {
        false
    }
    // Inert walk: pure register + pad bank; pin edges are surfaced by the bus GPIO-diff pass, not tick().
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    /// CMSDK AHB GPIO exposes a combined level IRQ for the enabled, latched
    /// pin interrupts. The bus reconciles it after register writes and
    /// external pad changes, so this register bank needs no per-cycle walk.
    fn irq_line_level(&self) -> Option<bool> {
        match &self.family {
            GpioFamily::Cmsdk(g) => Some(g.int_en & g.int_status != 0),
            _ => None,
        }
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let offset = self.sub_word_offset(offset);
        let reg_offset = offset & !3;
        let byte_offset = (offset % 4) as u32;
        let reg_val = self.read_reg(reg_offset);
        Ok(((reg_val >> (byte_offset * 8)) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let observed_before =
            (!self.stm32_observers.is_empty()).then(|| self.read_reg(self.odr_offset()));
        let offset = self.sub_word_offset(offset);
        let reg_offset = offset & !3;
        let byte_offset = (offset % 4) as u32;

        if reg_offset == 0x0C {
            tracing::trace!("GPIO ODR Write: byte {} = {:#x}", byte_offset, value);
        }

        // Nordic SET/CLR registers read the latch but write one-bit actions.
        // A narrow store must not replay those readback bits in other lanes.
        let nrf_action = matches!(&self.family, GpioFamily::Nrf52(_))
            && matches!(
                self.translate(reg_offset) + self.window_offset,
                0x508 | 0x50C | 0x518 | 0x51C
            );
        let mut reg_val = if nrf_action {
            0
        } else {
            self.read_reg(reg_offset)
        };
        let mask = 0xFF << (byte_offset * 8);
        reg_val &= !mask;
        reg_val |= (value as u32) << (byte_offset * 8);

        let before = if reg_offset == self.idr_offset() {
            self.capture_input_word()
        } else {
            0
        };
        self.mutate_pads(|s| s.write_reg(reg_offset, reg_val));
        self.observe_stm32_output_changes(observed_before);
        self.sync_stm32_af_observers();
        self.sync_wire_inputs();
        self.refresh_console_af();
        self.publish_open_drain();
        if reg_offset == self.idr_offset() {
            self.record_timer_input_edges(before);
        }
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_reg(offset & !3))
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let observed_before =
            (!self.stm32_observers.is_empty()).then(|| self.read_reg(self.odr_offset()));
        // GPIO data registers are word-access. BSRR (atomic set/reset) only
        // behaves correctly when the whole 32-bit word is presented at once:
        // the default byte-decomposition would split BSRR's set half (low 16)
        // from its reset half (high 16) into separate write_reg calls, so a
        // pin named in both halves loses the BS-over-BR priority rule (set
        // wins). Silicon performs the STR as one 32-bit transaction; mirror
        // that by handing write_reg the full word. Silicon-verified on the
        // bench STM32F103 (stm32f1_exec_oracle::gpioa_bsrr_set_reset).
        let input_reg = (offset & !3) == self.idr_offset();
        let before = if input_reg {
            self.capture_input_word()
        } else {
            0
        };
        self.mutate_pads(|s| s.write_reg(offset & !3, value));
        self.observe_stm32_output_changes(observed_before);
        self.sync_stm32_af_observers();
        self.sync_wire_inputs();
        self.refresh_console_af();
        self.publish_open_drain();
        if input_reg {
            self.record_timer_input_edges(before);
        }
        Ok(())
    }

    fn read_gpio_input(&self, pin: u8) -> Option<bool> {
        if pin >= self.pin_count() {
            return None;
        }
        let reg = self.read_reg(self.idr_offset());
        Some((reg & (1u32 << pin)) != 0)
    }

    fn read_gpio_input_word(&self) -> u32 {
        // The same register `read_gpio_input` reads, read ONCE instead of once
        // per pin. Physical pins beyond `pin_count()` return `None`; their
        // backing register bits are masked to zero, so this word is still the
        // exact value the default low-to-high loop assembles before it stops.
        // Every family's input offset comes from `idr_offset`. Nordic IN and
        // EFR32 DIN snapshots can bypass the register decoder only when the
        // window algebra resolves exactly to that family's input register.
        // Saturating subtraction for an invalid window must still take the
        // old decoder path (including its unknown-register census).
        //
        // Worth overriding because `read_reg` on the input offset is not a field
        // load: it evaluates `effective_idr` (STM32 F1/V2, Kinetis, nRF52) or
        // the Series-2 DIN path (`Efr32s2Gpio::read_reg`, which alone was 60% of
        // all retired instructions on efr32mg26 before this).
        match &self.family {
            GpioFamily::Nrf52(g)
                if (!self.nrf54l_offsets && self.window_offset <= 0x510)
                    || (self.nrf54l_offsets && self.window_offset <= 0x00C) =>
            {
                self.nrf52_in_with_claims(g, g.effective_in())
            }
            // EFR32 polls four ports at each GPIO boundary. Its DIN is already
            // resolved by the family; STM32 AF input processing does not apply.
            // Reject translated or saturated windows so their decoder behavior
            // (including unknown-register census) remains unchanged.
            GpioFamily::Efr32s2(g) if !self.nrf54l_offsets && self.window_offset <= 0x14 => {
                g.effective_din()
            }
            _ => self.read_reg(self.idr_offset()),
        }
    }

    fn pins(&self) -> Option<&dyn crate::pins::PinPort> {
        Some(self)
    }

    fn pins_mut(&mut self) -> Option<&mut dyn crate::pins::PinPort> {
        Some(self)
    }

    fn gpio_routing(&self, pin: u8) -> Option<GpioRouting> {
        let mode = self.pad_mode(pin)?;
        // func: a pad whose AF routing resolves to a wired peripheral signal
        // names it ("SPI1_SCK", "I2C1_SDA"); otherwise STM32 V2 exposes the raw
        // AFR nibble → "AF<n>" (no full AF→signal table; that is out of scope).
        // Everything else: None — null over a guess.
        let func = if mode == GpioMode::Af {
            if let Some(func) = self.pad_routes.func(pin, |p| {
                Self::selected_function(&self.family, self.pad_claims.as_ref(), p)
            }) {
                Some(func.to_string())
            } else if let Some(func) = self.capture_func(pin) {
                Some(func.to_string())
            } else if let GpioFamily::Stm32V2(g) = &self.family {
                let (afr_off, sh) = if pin < 8 {
                    (0x20, (pin * 4) as u32)
                } else {
                    (0x24, ((pin - 8) * 4) as u32)
                };
                Some(format!("AF{}", (g.read_reg(afr_off) >> sh) & 0xF))
            } else if let GpioFamily::SamPort(g) = &self.family {
                // The SAM datasheet labels peripheral functions by LETTER
                // (PMUX 0 = A, 1 = B, … 7 = H), and the pin-function tables in
                // every SAM datasheet are indexed by that letter. Reporting
                // "PMUX_C" is the silicon's own name for the selection; which
                // SERCOM instance that letter lands on is a per-pin table this
                // model does not hold, so it is not invented here.
                g.pmux_of(pin)
                    .map(|sel| format!("PMUX_{}", (b'A' + sel) as char))
            } else {
                None
            }
        } else {
            None
        };
        Some(GpioRouting { mode, func })
    }

    fn read_gpio_is_output(&self, pin: u8) -> Option<bool> {
        self.pad_mode(pin).map(|mode| mode == GpioMode::Output)
    }

    fn gpio_pin_is_released(&self, pin: u8) -> bool {
        // F1 CRL/CRH and V2 MODER disconnect the driver in input mode
        // without clearing ODR. Open-drain masters release the line this way.
        matches!(
            self.register_layout(),
            GpioRegisterLayout::Stm32F1 | GpioRegisterLayout::Stm32V2
        ) && pin < 16
            && self.pad_mode(pin) == Some(GpioMode::Input)
    }

    fn gpio_port_offsets(&self) -> Option<GpioPortOffsets> {
        Some(GpioPortOffsets {
            output: self.odr_offset(),
            input: self.idr_offset(),
        })
    }

    fn read_gpio_output(&self, pin: u8) -> Option<bool> {
        if pin >= self.pin_count() {
            return None;
        }
        if let GpioFamily::RaPort(g) = &self.family {
            if pin >= 16 {
                return None;
            }
            return Some((g.podr & (1u16 << pin)) != 0);
        }
        let reg = self.read_reg(self.odr_offset());
        Some((reg & (1u32 << pin)) != 0)
    }

    fn read_gpio_latch(&self, pin: u8) -> Option<bool> {
        if pin >= self.pin_count() {
            return None;
        }
        // Read stored state directly: some families expose pad values at
        // the output register address, and windows can translate offsets.
        let latch = match &self.family {
            GpioFamily::Stm32F1(g) => g.odr,
            GpioFamily::Stm32V2(g) => g.odr,
            GpioFamily::Da14(g) => g.out,
            _ => return None,
        };
        Some(latch & (1u32 << pin) != 0)
    }

    fn bind_timer_capture_pad(
        &mut self,
        pin: u8,
        af: Option<u8>,
        timer: usize,
        ti: u8,
        func: &'static str,
    ) -> bool {
        let fits = match (&self.family, af) {
            (GpioFamily::Stm32V2(_), Some(_)) => pin < 16,
            (GpioFamily::Stm32F1(_), None) => pin < 16,
            _ => false,
        };
        if fits {
            self.add_timer_capture_route(pin, af, timer, ti, func);
        }
        fits
    }

    /// STM32: conditional — see
    /// [`crate::peripherals::pad_routing::PadRoutes::bind_when_driving`]. On
    /// F1 the timer channel outputs share their DEFAULT pads with
    /// SPI1/USART/I²C. On V2 the AFR nibble already picks the timer, but a
    /// channel in input-capture mode (or with `CCxE = 0`) must leave the pad
    /// to its capture route / the outside world, so it is conditional too.
    fn bind_timer_output_pad(
        &mut self,
        cell: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
        pin: u8,
        af: Option<u8>,
        line: usize,
        func: &'static str,
    ) -> bool {
        match (&self.family, af) {
            (GpioFamily::Stm32F1(_), None) if pin < 16 => {
                self.pad_routes
                    .bind_when_driving(cell, pin, None, line, func);
                true
            }
            (GpioFamily::Stm32V2(_), Some(af)) if pin < 16 && af < 16 => {
                self.pad_routes
                    .bind_when_driving(cell, pin, Some(u32::from(af)), line, func);
                true
            }
            // SAM TC waveform outputs are PMUX function E (DS60001507F 6.1).
            (GpioFamily::SamPort(_), None) if pin < 32 => {
                self.pad_routes.bind(cell, pin, Some(4), line, func);
                true
            }
            // RA GPT GTIOCnA/B are PmnPFS PSEL 00011 (Zephyr
            // `RA_PSEL_GPT1`, the EK-RA8M1/EK-RA6M5 pinctrl's GTIOC pads).
            (GpioFamily::RaPort(_), None) if pin < 16 => {
                self.pad_routes
                    .bind(cell, pin, Some(RA_PSEL_GPT), line, func);
                true
            }
            _ => false,
        }
    }

    fn bind_timer_output_pad_function(
        &mut self,
        cell: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
        pin: u8,
        function: u32,
        line: usize,
        func: &'static str,
    ) -> bool {
        match self.family {
            GpioFamily::SamPort(_) if pin < 32 && function < 16 => {
                self.pad_routes.bind(cell, pin, Some(function), line, func);
                true
            }
            _ => false,
        }
    }

    fn take_timer_input_edges(&mut self) -> Vec<TimerInputEdge> {
        std::mem::take(&mut self.timer_edges)
    }

    fn reads_pad_claims(&self) -> bool {
        self.pad_claims.is_some()
    }

    fn take_wire_input_edges(&mut self) -> Vec<crate::peripherals::pad_lines::WireInputEdge> {
        std::mem::take(&mut self.wire_edges)
    }

    fn watch_pad_level(
        &mut self,
        pin: u8,
        cell: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> bool {
        let Some(level) = self.pad_level(pin) else {
            return false;
        };
        cell.store(level, std::sync::atomic::Ordering::Relaxed);
        self.pin_cells.push((pin, cell));
        true
    }

    fn snapshot(&self) -> serde_json::Value {
        // Serialize the active family's register struct directly (flat), so the
        // snapshot keeps registers like `odr` at top level (no variant tag) —
        // matching the pre-split format the snapshot contract depends on.
        match &self.family {
            GpioFamily::Stm32F1(g) => serde_json::to_value(g),
            GpioFamily::Stm32V2(g) => serde_json::to_value(g),
            GpioFamily::Nrf52(g) => serde_json::to_value(g),
            GpioFamily::Kinetis(g) => serde_json::to_value(g),
            GpioFamily::Efr32s2(g) => serde_json::to_value(g),
            GpioFamily::Efm32s0(g) => serde_json::to_value(g),
            GpioFamily::SamPort(g) => serde_json::to_value(g),
            GpioFamily::RaPort(g) => serde_json::to_value(g),
            GpioFamily::Imxrt(g) => serde_json::to_value(g),
            GpioFamily::Lpc2xxx(g) => serde_json::to_value(g),
            GpioFamily::EosS3(g) => serde_json::to_value(g),
            GpioFamily::Max32650(g) => serde_json::to_value(g),
            GpioFamily::Da14(g) => serde_json::to_value(g),
            GpioFamily::Cmsdk(g) => serde_json::to_value(g),
        }
        .unwrap_or(serde_json::Value::Null)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod routing_tests {
    use super::{GpioFamily, GpioMode, GpioPort, GpioRegisterLayout};
    use crate::Peripheral;
    use std::str::FromStr;

    #[test]
    fn efr32_snapshot_matches_independent_window_address_algebra() {
        for translated in [false, true] {
            for window in 0u64..=0x800 {
                let mut port = GpioPort::new_with_layout(GpioRegisterLayout::Efr32s2);
                port.write_u32(0x04, 0x4444_4444).unwrap();
                port.write_u32(0x0c, 0x4444_4444).unwrap();
                port.write_u32(0x10, 0xa55a).unwrap();
                let mut port = port.with_window_offset(window);
                port.nrf54l_offsets = translated;

                // DIN is 0x14 in the Series-2 map. Work from that register
                // address, independently of the optimized branch. A malformed
                // compact translation adds 0x504 to these relative offsets;
                // a window past DIN saturates the relative address at zero.
                let relative = 0x14u64.saturating_sub(window);
                let decoded = relative + window + if translated { 0x504 } else { 0 };
                let expected = if decoded == 0x14 { 0xa55a } else { 0 };
                assert_eq!(
                    port.read_gpio_input_word(),
                    expected,
                    "translated={translated}, window={window:#x}, decoded={decoded:#x}"
                );
                assert_eq!(
                    port.read_gpio_input_word(),
                    port.read_reg(port.idr_offset()),
                    "translated={translated}, window={window:#x}"
                );
            }
        }
    }

    #[test]
    fn efr32_snapshot_matches_mmio_and_pin_resolution_across_drive_modes() {
        use crate::peripherals::pad_lines::{LineDrive, PadLines};
        use std::sync::Arc;

        // Both register halves exercise every mode, including input pulls,
        // push-pull output, and open-drain drive/release. Mixed external masks
        // distinguish an undriven pull from an externally held low input.
        for (model, modeh) in [(0x7654_3210u32, 0xfedc_ba98u32), (0xfedc_ba98, 0x7654_3210)] {
            for dout in [0u32, 0xffff, 0xa55a, 0x5aa5] {
                for external in [0u32, 0xffff, 0x5555, 0xaaaa] {
                    for levels in [0u32, 0xffff, 0x6996] {
                        for window in [0u64, 4, 0x10, 0x14, 0x18, 0x500] {
                            let mut port = GpioPort::new_with_layout(GpioRegisterLayout::Efr32s2);
                            port.write_u32(0x04, model).unwrap();
                            port.write_u32(0x0c, modeh).unwrap();
                            port.write_u32(0x10, dout | 0xffff_0000).unwrap();
                            assert_eq!(port.read_u32(0x10).unwrap(), dout);
                            for pin in 0..16u8 {
                                if external & (1 << pin) != 0 {
                                    assert!(port.set_gpio_input(pin, levels & (1 << pin) != 0));
                                }
                            }
                            // An installed peripheral route must not cause a
                            // Series-2 snapshot to acquire STM32 AF semantics.
                            let lines = Arc::new(PadLines::new(&["CC0"], &[false]));
                            port.add_pad_route(&lines, 0, None, 0, "TIMER0_CC0");
                            lines.drive_line(0, LineDrive::PushPull, true);
                            let port = port.with_window_offset(window);

                            let mut expected = 0u32;
                            for pin in 0..16u8 {
                                let modes = if pin < 8 { model } else { modeh };
                                let mode = (modes >> (4 * (pin % 8))) & 0xf;
                                let output = dout & (1 << pin) != 0;
                                let held = external & (1 << pin) != 0;
                                let input = held && levels & (1 << pin) != 0;
                                // WIREDOR* (6, 7) is open-source and drives
                                // only a 1; WIREDAND* (8..15) is open-drain
                                // and drives only a 0. A released pin reads
                                // the external level, else its pull rail
                                // (pull-down for 7, pull-up for 10/11/14/15).
                                let level = match mode {
                                    2 | 3 if !held => output,
                                    4 | 5 => output,
                                    6 | 7 => output || input,
                                    10 | 11 | 14 | 15 if !held => output,
                                    8..=15 => output && input,
                                    _ => input,
                                };
                                expected |= u32::from(level) << pin;
                            }
                            // Invalid windows continue to decode an unknown
                            // register; they must not return the live DIN word.
                            if window > 0x14 {
                                expected = 0;
                            }
                            let snapshot = port.read_gpio_input_word();
                            assert_eq!(
                                snapshot, expected,
                                "model={model:#x}, modeh={modeh:#x}, dout={dout:#x}, \
                                 external={external:#x}, levels={levels:#x}, window={window:#x}"
                            );
                            assert_eq!(snapshot, port.read_u32(port.idr_offset()).unwrap());
                            let mut pins = 0u32;
                            for pin in 0..16u8 {
                                pins |= u32::from(port.read_gpio_input(pin).unwrap()) << pin;
                            }
                            assert_eq!(snapshot, pins);
                            assert_eq!(snapshot & 0xffff_0000, 0);
                            assert_eq!(port.read_gpio_input(16), None);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn nordic_snapshot_fast_guard_matches_independent_window_address_algebra() {
        for compact in [false, true] {
            for window in 0u64..=0x800 {
                let mut port = GpioPort::new_nrf52(32).with_window_offset(window);
                port.nrf54l_offsets = compact;
                // Independent public-map calculation, not the fast guard:
                // IN is 0x00c in the compact map and 0x510 in the original.
                let input: u64 = if compact { 0x00c } else { 0x510 };
                let relative = input.saturating_sub(window);
                let decoded = if compact {
                    match relative {
                        0x000..=0x01c => relative + 0x504,
                        0x024 => relative + 0x500,
                        0x080..=0x0fc => relative + 0x680,
                        other => other,
                    }
                } else {
                    relative
                } + window;
                let fast = (!compact && window <= 0x510) || (compact && window <= 0x00c);
                assert_eq!(
                    fast,
                    decoded == 0x510,
                    "compact={compact}, window={window:#x}"
                );
                assert_eq!(port.translate(port.idr_offset()) + window, decoded);
                if let GpioFamily::Nrf52(g) = &mut port.family {
                    g.idr = 0xa5a5_6996;
                    g.odr = 0x6996_a5a5;
                    g.dir = 0x00ff_ff00;
                }
                assert_eq!(
                    port.read_gpio_input_word(),
                    port.read_reg(port.idr_offset()),
                    "compact={compact}, window={window:#x}"
                );
            }
        }
    }

    #[test]
    fn nordic_snapshot_matches_mmio_and_all_single_pin_reads() {
        // Normal/compact nRF52, valid IN boundaries, invalid windows, and all
        // physical nRF54LM20A port widths. Aligned windows also permit exact
        // comparison with the public word MMIO transaction's alignment rule.
        for (compact, width, window) in [
            (false, 32, 0),
            (false, 16, 0x500),
            (false, 32, 0x510),
            (false, 32, 0x514),
            (false, 32, 0x800),
            (true, 10, 0),
            (true, 32, 0),
            (true, 11, 0),
            (true, 13, 0),
            (true, 32, 0x00c),
            (true, 32, 0x010),
            (true, 32, 0x800),
        ] {
            let mut port = if compact {
                GpioPort::new_nrf54l(width)
            } else {
                GpioPort::new_nrf52(width)
            }
            .with_window_offset(window);
            for pull in [0, 1, 2, 3] {
                // Configure the physical model directly so even intentionally
                // malformed windows exercise nonzero, distinguishable state.
                if let GpioFamily::Nrf52(g) = &mut port.family {
                    g.write_reg(0x700, pull << 2); // input resistor
                    g.write_reg(0x704, 1 | (pull << 2)); // output wins
                    g.write_reg(0x708, pull << 2); // external drive wins
                    g.write_reg(0x504, 0xaaaa_aaaa);
                    g.write_reg(0x514, 0x5555_5552);
                }
                assert!(port.set_gpio_input(2, false));
                let mut single = 0u32;
                for pin in 0..width.min(32) as u8 {
                    single |= u32::from(port.read_gpio_input(pin).unwrap()) << pin;
                }
                let pin_count = width.min(32) as u8;
                assert_eq!(port.read_gpio_input(pin_count), None);
                assert_eq!(port.read_gpio_output(pin_count), None);
                assert_eq!(port.read_gpio_input_word(), single);
                assert_eq!(
                    port.read_gpio_input_word(),
                    port.read_u32(port.idr_offset()).unwrap()
                );
                assert!(port.set_gpio_input(2, true));
                assert_eq!(
                    port.read_gpio_input_word(),
                    port.read_u32(port.idr_offset()).unwrap()
                );
            }
        }
    }

    #[test]
    // Zero-valued nibbles are kept explicit: each term documents one pin's slot
    // in the register layout the assertions below depend on.
    #[allow(clippy::identity_op)]
    fn stm32f1_routing_modes() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Stm32F1);
        // CRL nibbles: pin0 = MODE01/CNF00 (output), pin1 = MODE01/CNF10 (AF),
        // pin2 = MODE00/CNF00 (analog input), pin3 = MODE00/CNF01 (float input).
        let crl = 0b0001 | (0b1001 << 4) | (0b0000 << 8) | (0b0100 << 12);
        g.write_u32(0x00, crl).unwrap();
        assert_eq!(g.gpio_routing(0).unwrap().mode, GpioMode::Output);
        let af = g.gpio_routing(1).unwrap();
        assert_eq!(af.mode, GpioMode::Af);
        assert!(af.func.is_none(), "F1 has no AF→signal index table");
        assert_eq!(g.gpio_routing(2).unwrap().mode, GpioMode::Analog);
        assert_eq!(g.gpio_routing(3).unwrap().mode, GpioMode::Input);
        assert!(g.gpio_routing(32).is_none(), "out-of-range pin");
    }

    #[test]
    // Zero-valued fields kept explicit — same rationale as stm32f1_routing_modes.
    #[allow(clippy::identity_op)]
    fn stm32v2_routing_modes_and_af_number() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2);
        // MODER: pin0=01 output, pin1=10 AF, pin2=00 input, pin3=11 analog.
        g.write_u32(0x00, 0b01 | (0b10 << 2) | (0b00 << 4) | (0b11 << 6))
            .unwrap();
        // AFRL: pin1 nibble (bits 4..8) = 4 → "AF4".
        g.write_u32(0x20, 4 << 4).unwrap();
        assert_eq!(g.gpio_routing(0).unwrap().mode, GpioMode::Output);
        let af = g.gpio_routing(1).unwrap();
        assert_eq!(af.mode, GpioMode::Af);
        assert_eq!(af.func.as_deref(), Some("AF4"));
        assert_eq!(g.gpio_routing(2).unwrap().mode, GpioMode::Input);
        assert_eq!(g.gpio_routing(3).unwrap().mode, GpioMode::Analog);
    }

    #[test]
    fn nrf52_routing_from_dir() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Nrf52);
        g.write_u32(0x514, 1 << 5).unwrap(); // DIR: pin5 output
        assert_eq!(g.gpio_routing(5).unwrap().mode, GpioMode::Output);
        assert!(g.gpio_routing(5).unwrap().func.is_none());
        assert_eq!(g.gpio_routing(6).unwrap().mode, GpioMode::Input);
    }

    #[test]
    fn nrf52_pin_cnf_dir_syncs_bulk_dir_and_pad() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Nrf52);
        // Arduino/nrfx: DIR via PIN_CNF only, then OUTSET/OUTCLR.
        g.write_u32(0x700 + 13 * 4, 1).unwrap(); // PIN_CNF[13].DIR = Output
        assert_eq!(g.gpio_routing(13).unwrap().mode, GpioMode::Output);
        assert_eq!(g.read_gpio_pad(13), Some(false));
        g.write_u32(0x508, 1 << 13).unwrap(); // OUTSET pin 13
        assert_eq!(g.read_gpio_pad(13), Some(true));
        g.write_u32(0x50C, 1 << 13).unwrap(); // OUTCLR
        assert_eq!(g.read_gpio_pad(13), Some(false));
    }

    /// LPC21xx/22xx legacy GPIO: IOSET/IOCLR act on the latch, IOSET reads
    /// it back, IOCLR reads 0, IOPIN mixes the latch through IODIR with the
    /// external input, and a write to IOPIN is ignored.
    #[test]
    fn lpc2xxx_ioset_ioclr_iodir_iopin() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Lpc2xxx);
        g.write_u32(0x4, (1 << 10) | (1 << 11)).unwrap(); // IOSET
        g.write_u32(0xC, 1 << 11).unwrap(); // IOCLR
        assert_eq!(g.read_u32(0x4).unwrap(), 1 << 10);
        assert_eq!(g.read_u32(0xC).unwrap(), 0);
        assert_eq!(
            g.read_u32(0x0).unwrap(),
            0,
            "latch is not on a pad while IODIR = 0"
        );
        g.write_u32(0x8, 1 << 10).unwrap(); // IODIR
        assert_eq!(g.read_u32(0x0).unwrap(), 1 << 10);
        assert_eq!(g.read_gpio_pad(10), Some(true));
        assert_eq!(g.gpio_routing(10).unwrap().mode, GpioMode::Output);
        assert_eq!(g.gpio_routing(5).unwrap().mode, GpioMode::Input);
        assert!(g.set_gpio_input(5, true));
        assert_eq!(g.read_u32(0x0).unwrap(), (1 << 10) | (1 << 5));
        g.write_u32(0x0, 0).unwrap(); // IOPIN write: not modelled
        assert_eq!(g.read_u32(0x4).unwrap(), 1 << 10);
        assert_eq!(g.odr_offset(), 0x4);
        assert_eq!(g.idr_offset(), 0x0);
    }

    /// MAX32650 GPIO: EN/OUT_EN/OUT SET-CLR aliases, IN masked by IN_EN,
    /// PDPU_SEL pulls on undriven pads, EN = 0 reports AF.
    #[test]
    fn max32650_en_outen_out_in_pulls() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Max32650);
        assert_eq!(g.read_u32(0x00).unwrap(), u32::MAX, "EN resets to GPIO");
        assert_eq!(g.read_u32(0x30).unwrap(), u32::MAX, "IN_EN resets on");
        g.write_u32(0x10, 1 << 14).unwrap(); // OUT_EN_SET
        g.write_u32(0x1C, (1 << 14) | (1 << 15)).unwrap(); // OUT_SET
        g.write_u32(0x20, 1 << 15).unwrap(); // OUT_CLR
        assert_eq!(g.read_u32(0x18).unwrap(), 1 << 14);
        assert_eq!(g.read_u32(0x1C).unwrap(), 0, "OUT_SET is write-only");
        assert_eq!(g.read_u32(0x0C).unwrap(), 1 << 14);
        assert_eq!(
            g.read_u32(0x24).unwrap(),
            1 << 14,
            "IN reads the driven pad"
        );
        assert_eq!(g.read_gpio_pad(14), Some(true));
        assert_eq!(g.gpio_routing(14).unwrap().mode, GpioMode::Output);
        assert_eq!(g.gpio_routing(3).unwrap().mode, GpioMode::Input);
        g.write_u32(0x60, 1 << 3).unwrap(); // PDPU_SEL0: pull-up on P3
        assert_eq!(g.read_u32(0x24).unwrap() & (1 << 3), 1 << 3);
        assert!(g.set_gpio_input(3, false));
        assert_eq!(
            g.read_u32(0x24).unwrap() & (1 << 3),
            0,
            "outside beats pull"
        );
        g.write_u32(0x30, 0).unwrap(); // IN_EN off
        assert_eq!(g.read_u32(0x24).unwrap(), 0);
        g.write_u32(0x08, 1 << 14).unwrap(); // EN_CLR: P14 to AF
        assert_eq!(g.read_u32(0x04).unwrap(), !(1u32 << 14));
        assert_eq!(g.gpio_routing(14).unwrap().mode, GpioMode::Af);
        assert_eq!(g.odr_offset(), 0x18);
        assert_eq!(g.idr_offset(), 0x24);
    }

    /// DA14592 GPIO: interleaved P0/P1 DATA/SET/RESET, per-pad MODE (PUPD
    /// pulls and output, PID != 0 reports AF), reset MODE 0x200 pull-down.
    #[test]
    fn da14_data_set_reset_mode_pulls() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Da14);
        assert_eq!(g.read_u32(0x18).unwrap(), 0x200, "P0_00_MODE reset");
        assert_eq!(g.read_u32(0x94).unwrap(), 0x200, "P1_15_MODE reset");
        assert_eq!(g.read_u32(0x00).unwrap(), 0, "pull-downs at reset");
        g.write_u32(0x18 + 4 * 5, 0x300).unwrap(); // P0_05 output
        g.write_u32(0x58 + 4 * 2, 0x300).unwrap(); // P1_02 output
        g.write_u32(0x08, (1 << 5) | (1 << 6)).unwrap(); // P0_SET
        g.write_u32(0x0C, 1 << 2).unwrap(); // P1_SET
        assert_eq!(g.read_u32(0x08).unwrap(), 0, "SET reads 0");
        assert_eq!(g.read_u32(0x00).unwrap(), 1 << 5, "P0_DATA: driven pad");
        assert_eq!(g.read_u32(0x04).unwrap(), 1 << 2, "P1_DATA: driven pad");
        assert_eq!(g.read_gpio_pad(18), Some(true), "P1.2 is pad 18");
        g.write_u32(0x10, 1 << 5).unwrap(); // P0_RESET clears only P0.5
        assert_eq!(g.read_u32(0x00).unwrap(), 0);
        assert_eq!(g.read_u32(0x04).unwrap(), 1 << 2, "P1 untouched");
        g.write_u32(0x14, 1 << 2).unwrap();
        assert_eq!(g.read_u32(0x04).unwrap(), 0);
        g.write_u32(0x18 + 4 * 3, 0x100).unwrap(); // P0_03 input pull-up
        assert_eq!(g.read_u32(0x00).unwrap(), 1 << 3);
        assert!(g.set_gpio_input(3, false));
        assert_eq!(
            g.read_u32(0x00).unwrap() & (1 << 3),
            0,
            "outside beats pull"
        );
        assert_eq!(g.gpio_routing(5).unwrap().mode, GpioMode::Output);
        assert_eq!(g.gpio_routing(3).unwrap().mode, GpioMode::Input);
        g.write_u32(0x18 + 4 * 9, 0x201).unwrap(); // P0_09 PID 1
        assert_eq!(g.gpio_routing(9).unwrap().mode, GpioMode::Af);
        g.write_u32(0x00, 0xFFFF_FFFF).unwrap(); // P0_DATA write: P0 latch only
        g.write_u32(0x18 + 4 * 7, 0x700).unwrap(); // P0_07 open drain output
        assert_eq!(
            g.read_u32(0x00).unwrap() & (1 << 7),
            0,
            "OD high is released"
        );
        g.write_u32(0x10, 1 << 7).unwrap();
        assert_eq!(g.read_u32(0x00).unwrap() & (1 << 7), 0, "OD low drives");
        assert_eq!(g.read_u32(0x04).unwrap(), 0, "P1 latch kept");
        g.write_u32(0xA4, 0x1_0010).unwrap();
        assert_eq!(g.read_u32(0xA4).unwrap(), 0x10, "WEAK_CTRL 16 bits");
    }

    /// CMSDK AHB GPIO (UT32M0R500): DATA reads the pad, OUTEN set/clear,
    /// UT32 pulls, masked byte writes, ALTFUNC reset value, INTSTATUS latch.
    #[test]
    fn cmsdk_outen_pulls_masked_bytes_interrupt_latch() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Cmsdk);
        assert_eq!(g.read_u32(0x00).unwrap(), 0, "floating inputs read 0");
        g.write_u32(0x40, 1 << 3).unwrap(); // PULL_ENABLE
        g.write_u32(0x44, 1 << 3).unwrap(); // PULL_UP_DOWN: up
        assert_eq!(g.read_u32(0x00).unwrap(), 1 << 3, "pull-up");
        assert!(g.set_gpio_input(3, false));
        assert_eq!(g.read_u32(0x00).unwrap(), 0, "outside beats pull");
        g.write_u32(0x10, 0x00F0).unwrap(); // OUTENSET 4..7
        g.write_u32(0x04, 0xFFFF_FFFF).unwrap(); // DATAOUT keeps 16 bits
        assert_eq!(g.read_u32(0x04).unwrap(), 0xFFFF);
        assert_eq!(g.read_u32(0x00).unwrap(), 0x00F0, "DATA = driven pads");
        assert_eq!(g.read_u32(0x14).unwrap(), 0x00F0, "OUTENCLR reads OUTEN");
        // MASKLOWBYTE[0x30] = 0x10: pin 4 stays 1, pin 5 cleared.
        g.write_u32(0x400 + 4 * 0x30, 0x10).unwrap();
        assert_eq!(g.read_u32(0x00).unwrap(), 0x00D0);
        assert_eq!(g.read_u32(0x400 + 4 * 0x30).unwrap(), 0x10);
        // MASKHIGHBYTE[0x01] = 0: DATAOUT pin 8 cleared, others kept.
        g.write_u32(0x800 + 4, 0).unwrap();
        assert_eq!(g.read_u32(0x04).unwrap(), 0xFEDF);
        assert_eq!(g.gpio_routing(4).unwrap().mode, GpioMode::Output);
        assert_eq!(g.gpio_routing(3).unwrap().mode, GpioMode::Input);
        g.write_u32(0x18, 1 << 4).unwrap(); // ALTFUNCSET
        assert_eq!(g.gpio_routing(4).unwrap().mode, GpioMode::Af);
        assert_eq!(g.read_u32(0x00).unwrap() & (1 << 4), 0, "AF pad not driven");
        // Falling edge on pin 3 (INTTYPE 1, INTPOL 0), then w1c.
        g.write_u32(0x28, 1 << 3).unwrap();
        g.write_u32(0x20, 1 << 3).unwrap();
        // The earlier 1 -> 0 change latched as a low-level source (type 0).
        assert_eq!(
            g.read_u32(0x38).unwrap() & (1 << 3),
            1 << 3,
            "level latched"
        );
        g.write_u32(0x38, 0xFFFF).unwrap();
        assert!(g.set_gpio_input(3, true));
        assert_eq!(g.read_u32(0x38).unwrap() & (1 << 3), 0, "rising: no");
        assert!(g.set_gpio_input(3, false));
        assert_eq!(g.read_u32(0x38).unwrap() & (1 << 3), 1 << 3, "falling");
        g.write_u32(0x38, 1 << 3).unwrap();
        assert_eq!(g.read_u32(0x38).unwrap() & (1 << 3), 0, "INTCLEAR");
        let gpio2 = GpioPort::new_cmsdk(0xFFFF);
        assert_eq!(gpio2.read_u32(0x18).unwrap(), 0xFFFF, "ALTFUNC reset");
    }

    #[test]
    fn cmsdk_combined_irq_tracks_enabled_latched_status() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Cmsdk);
        assert_eq!(g.irq_line_level(), Some(false));

        // Configure pin 3 for a rising-edge interrupt and present its low
        // baseline before enabling the source.
        g.write_u32(0x28, 1 << 3).unwrap(); // INTTYPESET
        g.write_u32(0x30, 1 << 3).unwrap(); // INTPOLSET
        assert!(g.set_gpio_input(3, false));
        g.write_u32(0x20, 1 << 3).unwrap(); // INTENSET
        assert_eq!(g.irq_line_level(), Some(false));

        assert!(g.set_gpio_input(3, true));
        assert_eq!(g.read_u32(0x38).unwrap() & (1 << 3), 1 << 3);
        assert_eq!(g.irq_line_level(), Some(true));

        g.write_u32(0x38, 1 << 3).unwrap(); // INTSTATUS/INTCLEAR
        assert_eq!(g.irq_line_level(), Some(false));
    }

    /// EOS S3 MISC IO: IO_OUTPUT keeps bits [7:0] and drives the pads;
    /// IO_INPUT reads the injected pad inputs only and ignores writes.
    #[test]
    fn eos_s3_io_input_io_output() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::EosS3);
        g.write_u32(0x4, 0xFFFF_FF50).unwrap(); // IO_OUTPUT
        assert_eq!(g.read_u32(0x4).unwrap(), 0x50);
        assert_eq!(g.read_gpio_pad(4), Some(true));
        assert_eq!(g.read_gpio_pad(5), Some(false));
        assert_eq!(g.read_gpio_pad(8), None);
        assert_eq!(
            g.read_u32(0x0).unwrap(),
            0,
            "IO_INPUT does not echo IO_OUTPUT"
        );
        assert!(g.set_gpio_input(1, true));
        assert!(!g.set_gpio_input(8, true));
        assert_eq!(g.read_u32(0x0).unwrap(), 1 << 1);
        g.write_u32(0x0, 0xFF).unwrap(); // IO_INPUT is read-only
        assert_eq!(g.read_u32(0x0).unwrap(), 1 << 1);
        assert_eq!(g.gpio_routing(4).unwrap().mode, GpioMode::Output);
        assert_eq!(g.odr_offset(), 0x4);
        assert_eq!(g.idr_offset(), 0x0);
    }

    #[test]
    fn kinetis_routing_from_pddr() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Kinetis);
        g.write_u32(0x14, 1 << 3).unwrap(); // PDDR: pin3 output
        assert_eq!(g.gpio_routing(3).unwrap().mode, GpioMode::Output);
        assert_eq!(g.gpio_routing(4).unwrap().mode, GpioMode::Input);
    }

    /// A window offset shifts EVERY door into the model by the same amount —
    /// the MMIO reads/writes and the `odr_offset`/`idr_offset` the bus uses to
    /// resolve a pin to an address. If those two disagreed, a pin-bound device
    /// would be wired to an address the register path never serves.
    #[test]
    fn window_offset_shifts_mmio_and_the_pin_address_helpers_together() {
        // nRF53/nRF54 anchor: the window starts at OUT, 0x500 into the map.
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Nrf52).with_window_offset(0x500);

        assert_eq!(
            g.odr_offset(),
            0x004,
            "OUT is 0x504 - 0x500 into the window"
        );
        assert_eq!(g.idr_offset(), 0x010, "IN is 0x510 - 0x500 into the window");

        // PIN_CNF[7].DIR = Output, then OUTSET pin 7 — all at window-relative
        // offsets (0x700-0x500, 0x508-0x500).
        g.write_u32(0x200 + 7 * 4, 1).unwrap();
        g.write_u32(0x008, 1 << 7).unwrap();
        assert_eq!(g.read_gpio_pad(7), Some(true));
        assert_eq!(
            g.read_u32(g.odr_offset()).unwrap() & (1 << 7),
            1 << 7,
            "reading OUT through odr_offset() must see the same bit the MMIO \
             write set — the bus resolves pin addresses through this helper"
        );

        // And the un-offset default is untouched: same port, same registers,
        // at the block-start offsets every other Nordic part uses.
        let mut plain = GpioPort::new_with_layout(GpioRegisterLayout::Nrf52);
        assert_eq!(plain.odr_offset(), 0x504);
        plain.write_u32(0x700 + 7 * 4, 1).unwrap();
        plain.write_u32(0x508, 1 << 7).unwrap();
        assert_eq!(plain.read_gpio_pad(7), Some(true));
    }

    #[test]
    fn sam_port_from_str() {
        assert_eq!(
            GpioRegisterLayout::from_str("sam_port").unwrap(),
            GpioRegisterLayout::SamPort
        );
    }

    #[test]
    fn ra_port_pdr_podr() {
        // R01UH0887 §19 / FSP R_PORTn: PCNTR1 PDR[15:0], PODR[31:16];
        // PCNTR2 PIDR[15:0]. Uno R4 LED = P111 (port 1 bit 11).
        let mut p = GpioPort::new_with_layout(GpioRegisterLayout::RaPort);
        let bit = 1u32 << 11;
        p.write_u32(0x00, bit | (bit << 16)).unwrap(); // PDR=out, PODR=high
        assert_eq!(p.read_u32(0x00).unwrap() & bit, bit); // PDR
        assert_eq!(p.read_u32(0x00).unwrap() & (bit << 16), bit << 16); // PODR
        assert_eq!(p.read_u32(0x04).unwrap() & bit, bit); // PIDR follows driven out
        p.write_u32(0x08, bit << 16).unwrap(); // PCNTR3 PORR clears PODR
        assert_eq!(p.read_u32(0x04).unwrap() & bit, 0);
        p.write_u32(0x08, bit).unwrap(); // PCNTR3 POSR sets PODR
        assert_eq!(p.read_u32(0x04).unwrap() & bit, bit);
    }

    #[test]
    fn ra_port_16_bit_aliases_follow_the_part() {
        // RA8 (FSP R7FA8M1AH.h): PDR +0x0, PODR +0x2, PIDR +0x4, POSR +0x8.
        let mut p = GpioPort::new_with_layout(GpioRegisterLayout::RaPort);
        p.write_u16(0x00, 1 << 6).unwrap();
        p.write_u16(0x02, 1 << 6).unwrap();
        assert_eq!(p.read_u32(0x00).unwrap(), 0x0040_0040);
        assert_eq!(p.read_u16(0x04).unwrap(), 1 << 6, "PIDR");
        p.write_u16(0x0A, 1 << 6).unwrap(); // PORR
        assert_eq!(p.read_u16(0x02).unwrap(), 0, "PODR");
        // RA4/RA6 (R7FA6M5BH.h): PODR +0x0, PDR +0x2, EIDR +0x4, PIDR +0x6,
        // PORR +0x8, POSR +0xA. The 32-bit words keep the same halves.
        let mut p =
            GpioPort::new_with_layout(GpioRegisterLayout::RaPort).with_ra_swapped_half_aliases();
        p.write_u16(0x02, 1 << 6).unwrap(); // PDR
        assert_eq!(p.read_u32(0x00).unwrap(), 0x0000_0040);
        p.write_u16(0x00, 1 << 6).unwrap(); // PODR
        assert_eq!(p.read_u32(0x00).unwrap(), 0x0040_0040);
        assert_eq!(p.read_u16(0x00).unwrap(), 1 << 6, "PODR");
        assert_eq!(p.read_u16(0x06).unwrap(), 1 << 6, "PIDR");
        assert_eq!(p.read_u16(0x04).unwrap(), 0, "EIDR");
        p.write_u16(0x08, 1 << 6).unwrap(); // PORR
        assert_eq!(p.read_u32(0x00).unwrap(), 0x0000_0040);
        p.write_u16(0x0A, 1 << 6).unwrap(); // POSR
        assert_eq!(p.read_u32(0x00).unwrap(), 0x0040_0040);
        // A byte falls in its 16-bit alias: +0x0 is PODR[7:0].
        p.write(0x00, 0).unwrap();
        assert_eq!(p.read_u32(0x00).unwrap(), 0x0000_0040);
    }

    #[test]
    fn ra_port_from_str() {
        assert_eq!(
            GpioRegisterLayout::from_str("ra_port").unwrap(),
            GpioRegisterLayout::RaPort
        );
    }

    #[test]
    fn ra_port_input_latch_via_set_gpio_input() {
        let mut p = GpioPort::new_with_layout(GpioRegisterLayout::RaPort);
        assert!(p.set_gpio_input(11, true));
        assert_eq!(p.read_u32(0x04).unwrap() & (1 << 11), 1 << 11);
        assert!(p.set_gpio_input(11, false));
        assert_eq!(p.read_u32(0x04).unwrap() & (1 << 11), 0);
        // driven output still wins over latch
        let bit = 1u32 << 11;
        p.write_u32(0x00, bit | (bit << 16)).unwrap();
        p.set_gpio_input(11, false);
        assert_eq!(p.read_u32(0x04).unwrap() & bit, bit);
    }

    #[test]
    fn imxrt_dr_set_clear_toggle() {
        let mut p = GpioPort::new_with_layout(GpioRegisterLayout::Imxrt);
        let bit = 1u32 << 3;
        p.write_u32(0x04, bit).unwrap(); // GDIR: pin3 output
        p.write_u32(0x84, bit).unwrap(); // DR_SET
        assert_eq!(p.read_u32(0x00).unwrap() & bit, bit);
        p.write_u32(0x8C, bit).unwrap(); // DR_TOGGLE
        assert_eq!(p.read_u32(0x00).unwrap() & bit, 0);
        p.write_u32(0x8C, bit).unwrap(); // toggle back high
        assert_eq!(p.read_u32(0x00).unwrap() & bit, bit);
        p.write_u32(0x88, bit).unwrap(); // DR_CLEAR
        assert_eq!(p.read_u32(0x00).unwrap() & bit, 0);
    }

    #[test]
    fn imxrt_from_str() {
        assert_eq!(
            GpioRegisterLayout::from_str("imxrt").unwrap(),
            GpioRegisterLayout::Imxrt
        );
        assert_eq!(
            GpioRegisterLayout::from_str("imxrt_gpio").unwrap(),
            GpioRegisterLayout::Imxrt
        );
    }

    #[test]
    fn imxrt_input_latch_via_set_gpio_input() {
        let mut p = GpioPort::new_with_layout(GpioRegisterLayout::Imxrt);
        // pin 5 is input (GDIR bit clear)
        assert!(p.set_gpio_input(5, true));
        assert_eq!(p.read_u32(0x08).unwrap() & (1 << 5), 1 << 5);
        assert!(p.set_gpio_input(5, false));
        assert_eq!(p.read_u32(0x08).unwrap() & (1 << 5), 0);
        // driven output still wins over latch
        let bit = 1u32 << 5;
        p.write_u32(0x04, bit).unwrap(); // GDIR output
        p.write_u32(0x00, bit).unwrap(); // DR high
        p.set_gpio_input(5, false);
        assert_eq!(p.read_u32(0x08).unwrap() & bit, bit);
    }

    /// An input pin reads its pad level through DR too — the MCUXpresso
    /// `GPIO_PinRead` reads DR, and the FB200 stock firmware polls its
    /// footswitches that way. DR used to return the output latch (0), so an
    /// idle pull-up switch read as held down.
    #[test]
    fn imxrt_dr_reads_the_pad_for_input_pins() {
        let mut p = GpioPort::new_with_layout(GpioRegisterLayout::Imxrt);
        assert!(p.set_gpio_input(12, true));
        assert_eq!(p.read_u32(0x00).unwrap() & (1 << 12), 1 << 12);
        // ISR latched nothing: ICR defaults to low-level, the pin is high.
        assert_eq!(p.read_u32(0x18).unwrap() & (1 << 12), 0);
        assert!(p.set_gpio_input(12, false));
        assert_eq!(p.read_u32(0x00).unwrap() & (1 << 12), 0);
        // Falling-edge ICR (0b11) latches ISR; w1c clears it.
        p.write_u32(0x0C, 0b11 << 24).unwrap();
        assert!(p.set_gpio_input(12, true));
        assert!(p.set_gpio_input(12, false));
        assert_ne!(p.read_u32(0x18).unwrap() & (1 << 12), 0);
        p.write_u32(0x18, 1 << 12).unwrap();
        assert_eq!(p.read_u32(0x18).unwrap() & (1 << 12), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::{GpioPort, GpioRegisterLayout};
    use crate::Peripheral;

    #[test]
    fn gpio_latch_evidence_reads_stored_state_not_the_pad() {
        let mut stm = GpioPort::new();
        stm.write_u32(0x0c, 1 << 1).unwrap();
        assert_eq!(stm.read_gpio_is_output(1), Some(false));
        assert_eq!(stm.read_gpio_latch(1), Some(true));
        assert_eq!(stm.read_gpio_latch(16), None);

        let mut da14 = GpioPort::new_with_layout(GpioRegisterLayout::Da14);
        da14.write_u32(0x04, 1 << 1).unwrap();
        assert_eq!(da14.read_gpio_output(17), Some(false));
        assert_eq!(da14.read_gpio_latch(17), Some(true));
        assert_eq!(
            GpioPort::new_with_layout(GpioRegisterLayout::Nrf52).read_gpio_latch(1),
            None
        );
    }

    /// Read a full 32-bit register via the byte interface.
    fn rd32(g: &GpioPort, off: u64) -> u32 {
        let b0 = g.read(off).unwrap() as u32;
        let b1 = g.read(off + 1).unwrap() as u32;
        let b2 = g.read(off + 2).unwrap() as u32;
        let b3 = g.read(off + 3).unwrap() as u32;
        b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
    }

    #[test]
    fn test_gpio_reset_values() {
        let gpio = GpioPort::new();
        assert_eq!(rd32(&gpio, 0x00), 0x4444_4444); // CRL
        assert_eq!(rd32(&gpio, 0x04), 0x4444_4444); // CRH
        assert_eq!(rd32(&gpio, 0x0C) & 0xFFFF, 0); // ODR
    }

    #[test]
    fn wch_gpio_has_one_config_word_and_eight_pins() {
        let mut gpio = GpioPort::new_with_layout(GpioRegisterLayout::Wch);

        // WCH CH32V003 GPIO_TypeDef puts a reserved word at +0x04. It is not
        // the STM32F1 CFGHR register, so writes are ignored and reads return 0.
        assert_eq!(gpio.read_u32(0x04).unwrap(), 0);
        gpio.write_u32(0x04, 0x0000_0003).unwrap();
        assert_eq!(gpio.read_u32(0x04).unwrap(), 0);

        // CFGLR nibble 0 selects a push-pull output; BSHR sets PC0 and BCR
        // clears it. These offsets match WCH's own GPIO_TypeDef declaration.
        gpio.write_u32(0x00, 0x0000_0002).unwrap();
        gpio.write_u32(0x10, 1).unwrap();
        assert_eq!(gpio.read_u32(0x0C).unwrap() & 1, 1);
        assert_eq!(gpio.read_gpio_pad(0), Some(true));
        gpio.write_u32(0x14, 1).unwrap();
        assert_eq!(gpio.read_u32(0x0C).unwrap() & 1, 0);

        assert_eq!(gpio.pins().unwrap().pin_count(), 8);
        assert_eq!(gpio.read_gpio_input(8), None);
        assert_eq!(gpio.read_gpio_output(8), None);
        assert_eq!(gpio.read_gpio_is_output(8), None);
        assert_eq!(gpio.read_gpio_pad(8), None);
        assert_eq!(
            " ch32v003 ".parse::<GpioRegisterLayout>().unwrap(),
            GpioRegisterLayout::Wch
        );
        // Must not report Stm32F1, or bus::attach applies STM32F103 pad tables.
        assert_eq!(gpio.register_layout(), GpioRegisterLayout::Wch);
    }

    #[test]
    fn f1_lckr_sequence_freezes_locked_config_nibbles() {
        // RM0008 §9.2.7: LCKK reads 0 until the 1-0-1 key sequence completes
        // with the same LCK mask; then CRL/CRH nibbles of the locked pins keep
        // their value until reset. Unlocked pins and ODR stay writable.
        let mut gpio = GpioPort::new();
        gpio.write_u32(0x00, 0x4444_4443).unwrap(); // PA0 push-pull output
        gpio.write_u32(0x04, 0x4444_4448).unwrap(); // PA8 input with pull

        // A single LCKK=1 write does not lock or set LCKK.
        gpio.write_u32(0x18, 0x0001_0101).unwrap();
        assert_eq!(gpio.read_u32(0x18).unwrap(), 0x0000_0101);

        // A changed mask in the middle of the sequence restarts it.
        gpio.write_u32(0x18, 0x0000_0101).unwrap();
        gpio.write_u32(0x18, 0x0001_0001).unwrap();
        assert_eq!(gpio.read_u32(0x18).unwrap() & (1 << 16), 0);
        gpio.write_u32(0x00, 0x4444_4441).unwrap();
        assert_eq!(gpio.read_u32(0x00).unwrap(), 0x4444_4441);
        gpio.write_u32(0x00, 0x4444_4443).unwrap();

        // Full 1-0-1 sequence with mask PA0|PA8 locks both pins.
        gpio.write_u32(0x18, 0x0001_0101).unwrap();
        gpio.write_u32(0x18, 0x0000_0101).unwrap();
        gpio.write_u32(0x18, 0x0001_0101).unwrap();
        assert_eq!(gpio.read_u32(0x18).unwrap(), 0x0001_0101);

        gpio.write_u32(0x00, 0x3333_3334).unwrap();
        assert_eq!(gpio.read_u32(0x00).unwrap(), 0x3333_3333);
        gpio.write_u32(0x04, 0x1111_1114).unwrap();
        assert_eq!(gpio.read_u32(0x04).unwrap(), 0x1111_1118);
        gpio.write_u32(0x10, 0x0000_0001).unwrap();
        assert_eq!(gpio.read_u32(0x0C).unwrap() & 1, 1);

        // The latched key cannot be cleared or extended before reset.
        gpio.write_u32(0x18, 0x0000_FFFF).unwrap();
        gpio.write_u32(0x18, 0x0001_FFFF).unwrap();
        assert_eq!(gpio.read_u32(0x18).unwrap(), 0x0001_0101);
        gpio.write_u32(0x00, 0x4444_4444).unwrap();
        assert_eq!(gpio.read_u32(0x00).unwrap() & 0xF, 0x3);
    }

    #[test]
    fn v2_lckr_sequence_still_locks_moder() {
        let mut gpio = GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2);
        gpio.write_u32(0x00, 0x0000_0001).unwrap();
        gpio.write_u32(0x1C, 0x0001_0001).unwrap();
        gpio.write_u32(0x1C, 0x0000_0001).unwrap();
        gpio.write_u32(0x1C, 0x0001_0001).unwrap();
        assert_eq!(gpio.read_u32(0x1C).unwrap(), 0x0001_0001);
        gpio.write_u32(0x00, 0x0000_0002).unwrap();
        assert_eq!(gpio.read_u32(0x00).unwrap(), 0x0000_0001);
    }

    #[test]
    fn test_gpio_odr_write() {
        let mut gpio = GpioPort::new();
        gpio.write(0x0C, 0x55).unwrap(); // ODR byte 0
        gpio.write(0x0D, 0xAA).unwrap(); // ODR byte 1
        assert_eq!(rd32(&gpio, 0x0C) & 0xFFFF, 0xAA55);
    }

    #[test]
    fn test_gpio_bsrr_set() {
        let mut gpio = GpioPort::new();
        gpio.write(0x10, 0x01).unwrap(); // BSRR set pin 0
        assert_eq!(rd32(&gpio, 0x0C) & 0xFFFF, 0x0001);
    }

    #[test]
    fn test_gpio_bsrr_reset() {
        let mut gpio = GpioPort::new();
        gpio.write(0x0C, 0xFF).unwrap();
        gpio.write(0x0D, 0xFF).unwrap(); // ODR = 0xFFFF
        gpio.write(0x12, 0x01).unwrap(); // BSRR high half: reset pin 0
        assert_eq!(rd32(&gpio, 0x0C) & 0xFFFF, 0xFFFE);
    }

    #[test]
    fn test_gpio_bsrr_word_write_is_atomic_bs_priority() {
        // A whole-word BSRR write that names the same pin in both the set
        // (low 16) and reset (high 16) halves must apply BS-over-BR priority:
        // the pin ends up SET. The default byte-decomposition path would split
        // the two halves and let the reset clobber the set — silicon performs
        // one 32-bit transaction, so write_u32 must too.
        // Verified on bench STM32F103 (stm32f1_exec_oracle::gpioa_bsrr_set_reset).
        let mut gpio = GpioPort::new();
        // BSRR = 0x0010_0010 from ODR=0: BS pin4 + BR pin4 → pin4 SET.
        gpio.write_u32(0x10, 0x0010_0010).unwrap();
        assert_eq!(gpio.read_u32(0x0C).unwrap() & 0xFFFF, 0x0010);

        // BSRR = 0x00F0_000F from ODR=0x00FF: BR resets 4..7, BS sets 0..3.
        let mut g2 = GpioPort::new();
        g2.write_u32(0x10, 0x0000_00FF).unwrap(); // ODR = 0x00FF
        g2.write_u32(0x10, 0x00F0_000F).unwrap(); // → 0x000F
        assert_eq!(g2.read_u32(0x0C).unwrap() & 0xFFFF, 0x000F);
    }

    #[test]
    fn test_gpio_v2_moder_and_odr() {
        let mut gpio = GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2);
        // MODER @ 0x00
        gpio.write(0x00, 0xAA).unwrap();
        gpio.write(0x01, 0x55).unwrap();
        assert_eq!(rd32(&gpio, 0x00) & 0xFFFF, 0x55AA);
        // ODR @ 0x14
        gpio.write(0x14, 0x34).unwrap();
        gpio.write(0x15, 0x12).unwrap();
        assert_eq!(rd32(&gpio, 0x14) & 0xFFFF, 0x1234);
    }

    #[test]
    fn test_gpio_v2_security_reset_is_opt_in() {
        let gpio = GpioPort::new_stm32v2_with_resets(0, 0, 0);
        assert_eq!(rd32(&gpio, 0x30), 0);

        let u5 = GpioPort::new_stm32v2_with_resets_and_seccfgr(0, 0, 0, 0xFFFF);
        assert_eq!(rd32(&u5, 0x30), 0xFFFF);
    }

    #[test]
    fn test_gpio_v2_bsrr_and_brr() {
        let mut gpio = GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2);
        // BSRR @ 0x18 (set pin 0, reset pin 1)
        gpio.write(0x18, 0x01).unwrap();
        gpio.write(0x1A, 0x02).unwrap();
        assert_eq!(rd32(&gpio, 0x14) & 0x0003, 0x0001);
        // BRR @ 0x28 (reset pin 0)
        gpio.write(0x28, 0x01).unwrap();
        assert_eq!(rd32(&gpio, 0x14) & 0x0001, 0x0000);
    }
}

#[cfg(test)]
mod stm32_af_idr_tests {
    use super::{GpioPort, GpioRegisterLayout};
    use crate::logic_capture::PadDrive;
    use crate::peripherals::pad_lines::{LineDrive, PadLines};
    use crate::Peripheral;
    use std::sync::Arc;

    fn v2_routed() -> (GpioPort, Arc<PadLines>) {
        let mut gpio = GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2);
        let lines = Arc::new(PadLines::new(&["CH1N"], &[false]));
        gpio.add_pad_route(&lines, 13, Some(1), 0, "TIM1_CH1N");
        gpio.write_u32(0x00, 2 << 26).unwrap();
        gpio.write_u32(0x24, 1 << 20).unwrap();
        (gpio, lines)
    }

    #[test]
    fn v2_af_idr_matches_driven_pad_for_every_read_width() {
        let (gpio, lines) = v2_routed();
        for level in [true, false, true] {
            lines.drive_line(0, LineDrive::PushPull, level);
            assert_eq!(gpio.read_gpio_pad(13), Some(level));
            assert_eq!((gpio.read(0x11).unwrap() & (1 << 5)) != 0, level);
            assert_eq!((gpio.read_u16(0x10).unwrap() & (1 << 13)) != 0, level);
            assert_eq!((gpio.read_u32(0x10).unwrap() & (1 << 13)) != 0, level);
            assert_eq!(gpio.read_gpio_input(13), Some(level));
            assert_eq!((gpio.read_gpio_input_word() & (1 << 13)) != 0, level);
            assert_eq!(gpio.read_u32(0x14).unwrap(), 0, "ODR is not rewritten");
        }
    }

    #[test]
    fn v2_af_idr_preserves_mux_and_high_z_input_resolution() {
        let (mut gpio, lines) = v2_routed();
        let high = |g: &GpioPort| g.read_u32(0x10).unwrap() & (1 << 13) != 0;
        gpio.write_u32(0x0c, 2 << 26).unwrap(); // Pull down an undriven pad.
        lines.drive_line(0, LineDrive::PushPull, true);
        assert!(high(&gpio));
        lines.set_mode(0, LineDrive::Input);
        assert_eq!(gpio.read_gpio_pad_drive(13), Some(PadDrive::HighZ));
        assert!(!high(&gpio), "a released line does not retain its old high");
        gpio.write_u32(0x0c, 1 << 26).unwrap();
        assert!(high(&gpio), "the existing weak pull still resolves HighZ");
        gpio.set_gpio_input(13, false);
        assert!(
            !high(&gpio),
            "external input takes precedence over the pull"
        );
        gpio.set_gpio_input(13, true);
        assert!(high(&gpio));
        lines.drive_line(0, LineDrive::OpenDrain, false);
        assert!(!high(&gpio), "an active AF low is the native pad level");
        lines.drive_line(0, LineDrive::OpenDrain, true);
        assert!(
            high(&gpio),
            "released open drain retains external resolution"
        );
        lines.drive_line(0, LineDrive::PushPull, false);
        gpio.write_u32(0x24, 2 << 20).unwrap(); // Wrong AF: route is inactive.
        assert!(high(&gpio));
        gpio.write_u32(0x00, 0).unwrap(); // Plain input.
        assert!(high(&gpio));
        gpio.write_u32(0x00, 1 << 26).unwrap(); // Plain output, ODR remains 0.
        assert!(!high(&gpio));
        gpio.write_u32(0x00, 3 << 26).unwrap(); // Analog disables input buffer.
        assert!(!high(&gpio));
    }

    #[test]
    fn f1_af_idr_follows_fixed_route_and_translated_window() {
        let mut gpio = GpioPort::new_with_layout(GpioRegisterLayout::Stm32F1);
        let lines = Arc::new(PadLines::new(&["CH1N"], &[true]));
        gpio.add_pad_route(&lines, 13, None, 0, "TIM1_CH1N");
        gpio.write_u32(0x04, 0xb << 20).unwrap(); // AF push-pull output.
        assert_eq!(gpio.read_u32(0x08).unwrap() & (1 << 13), 1 << 13);
        // Input offset is relative to the declared MMIO window.
        let mut gpio = gpio.with_window_offset(4);
        assert_eq!(gpio.read_u32(0x04).unwrap() & (1 << 13), 1 << 13);
        lines.drive_line(0, LineDrive::PushPull, false);
        assert_eq!(gpio.read_u32(0x04).unwrap() & (1 << 13), 0);
        gpio.write_u32(0x00, 0x4 << 20).unwrap(); // Floating input, route disabled.
        gpio.set_gpio_input(13, true);
        assert_eq!(gpio.read_u32(0x04).unwrap() & (1 << 13), 1 << 13);
    }

    #[test]
    fn non_stm32_input_register_keeps_its_existing_semantics() {
        let mut gpio = GpioPort::new_with_layout(GpioRegisterLayout::SamPort);
        let lines = Arc::new(PadLines::new(&["TX"], &[true]));
        gpio.add_pad_route(&lines, 0, Some(2), 0, "SERCOM_TX");
        gpio.write(0x30, 2).unwrap(); // PMUX peripheral C.
        gpio.write(0x40, 3).unwrap(); // PINCFG PMUXEN and INEN.
        assert_eq!(gpio.read_gpio_pad(0), Some(true));
        assert_eq!(gpio.read_u32(0x20).unwrap() & 1, 0);
        assert_eq!(gpio.read_gpio_input(0), Some(false));
    }
}

#[cfg(test)]
mod idr_pin_level_tests {
    use super::{GpioPort, GpioRegisterLayout};
    use crate::Peripheral;

    fn v2() -> GpioPort {
        GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)
    }

    fn rd32(gpio: &GpioPort, off: u64) -> u32 {
        gpio.read_u32(off).unwrap()
    }

    /// On silicon, IDR reports the PIN level, not a private latch. A push-pull
    /// output drives its pin, so IDR must read back what ODR is driving.
    ///
    /// Regression test for a bug found by running the Arduino conformance
    /// sketch on STM32F401: `digitalRead()` on an OUTPUT pin read 0 forever,
    /// because V2Gpio returned its bare `idr` field. No Tier-1 fixture caught
    /// it — they all read back through ODR (0x14), which was always correct.
    #[test]
    fn v2_idr_reflects_push_pull_output_level() {
        let mut gpio = v2();

        // PA5 as general-purpose output (MODER 0b01), push-pull (OTYPER 0).
        gpio.write_u32(0x00, 0x1 << 10).unwrap();

        gpio.write_u32(0x18, 1 << 5).unwrap(); // BSRR set PA5
        assert_eq!(
            rd32(&gpio, 0x14) & (1 << 5),
            1 << 5,
            "ODR must latch the set"
        );
        assert_eq!(
            rd32(&gpio, 0x10) & (1 << 5),
            1 << 5,
            "IDR must report the driven HIGH level of a push-pull output"
        );

        gpio.write_u32(0x18, 1 << (5 + 16)).unwrap(); // BSRR reset PA5
        assert_eq!(
            rd32(&gpio, 0x10) & (1 << 5),
            0,
            "IDR must report the driven LOW level of a push-pull output"
        );
    }

    /// An open-drain output only pulls LOW. Driving a 1 releases the pin, so
    /// its level comes from the outside world rather than from ODR — the model
    /// must NOT mirror ODR in that direction.
    #[test]
    fn v2_idr_open_drain_only_mirrors_low() {
        let mut gpio = v2();

        // PA5 output, open-drain (OTYPER bit 5 set).
        gpio.write_u32(0x00, 0x1 << 10).unwrap();
        gpio.write_u32(0x04, 1 << 5).unwrap();

        gpio.write_u32(0x18, 1 << 5).unwrap(); // release (ODR=1)
        assert_eq!(
            rd32(&gpio, 0x10) & (1 << 5),
            0,
            "released open-drain pin must not mirror ODR; it floats to the latched input"
        );

        gpio.write_u32(0x18, 1 << (5 + 16)).unwrap(); // pull low (ODR=0)
        assert_eq!(
            rd32(&gpio, 0x10) & (1 << 5),
            0,
            "open-drain driving LOW reads LOW"
        );
    }

    /// A pin left as an input must keep reporting the latched input value, not
    /// ODR — otherwise the mirror would fabricate levels on undriven pins.
    #[test]
    fn v2_idr_input_pin_ignores_odr() {
        let mut gpio = v2();
        // MODER left at 0 => PA5 is an input. Write ODR anyway.
        gpio.write_u32(0x14, 1 << 5).unwrap();
        assert_eq!(
            rd32(&gpio, 0x10) & (1 << 5),
            0,
            "input pin must not take its level from ODR"
        );
    }

    #[test]
    fn v2_analog_mode_forces_idr_low_until_pin_becomes_digital_input() {
        let mut gpio = GpioPort::new_stm32v2_with_resets(0b11, 0, 0);
        assert!(gpio.set_gpio_input(0, true));
        assert_eq!(
            rd32(&gpio, 0x10) & 1,
            0,
            "analog mode disables the digital input path"
        );

        gpio.write_u32(0x00, 0).unwrap();
        assert_eq!(rd32(&gpio, 0x10) & 1, 1, "input mode exposes the pad level");
    }

    /// Nothing is wired to an input, so the pin is the pull. PUPDR is two bits
    /// per pin: 01 pull-up, 10 pull-down. Reset leaves the input latch at 0,
    /// which used to read as a held-low button.
    #[test]
    fn v2_idr_undriven_input_follows_pupdr() {
        let mut gpio = v2();
        // PA5 pull-up, PA6 pull-down. MODER stays input.
        gpio.write_u32(0x0C, (0b01 << 10) | (0b10 << 12)).unwrap();
        assert_eq!(rd32(&gpio, 0x10) & (1 << 5), 1 << 5, "pull-up reads high");
        assert_eq!(rd32(&gpio, 0x10) & (1 << 6), 0, "pull-down reads low");
    }

    /// A push-pull driver wins over the pull. The pin is PA5, driven high,
    /// with a pull-down requested.
    #[test]
    fn v2_idr_push_pull_ignores_pull() {
        let mut gpio = v2();
        gpio.write_u32(0x00, 0x1 << 10).unwrap(); // PA5 output
        gpio.write_u32(0x0C, 0b10 << 10).unwrap(); // pull-down
        gpio.write_u32(0x18, 1 << 5).unwrap(); // drive high
        assert_eq!(
            rd32(&gpio, 0x10) & (1 << 5),
            1 << 5,
            "driven high reads high despite the pull-down"
        );
    }

    /// An external driver beats the weak pull. A button holding the pad low
    /// must read low even though PUPDR asks for a pull-up.
    #[test]
    fn v2_idr_external_level_beats_pull() {
        let mut gpio = v2();
        gpio.write_u32(0x0C, 0b01 << 10).unwrap(); // PA5 pull-up
        assert!(gpio.set_gpio_input(5, false));
        assert_eq!(
            rd32(&gpio, 0x10) & (1 << 5),
            0,
            "a pad held low reads low through the pull-up"
        );
        assert!(gpio.set_gpio_input(5, true));
        assert_eq!(rd32(&gpio, 0x10) & (1 << 5), 1 << 5);
    }

    /// Open-drain released is not driven. A pull-up then holds the pad high;
    /// without one it stays at the latched input.
    #[test]
    fn v2_idr_released_open_drain_uses_pull() {
        let mut gpio = v2();
        gpio.write_u32(0x00, 0x1 << 10).unwrap();
        gpio.write_u32(0x04, 1 << 5).unwrap(); // open-drain
        gpio.write_u32(0x0C, 0b01 << 10).unwrap(); // pull-up
        gpio.write_u32(0x18, 1 << 5).unwrap(); // release
        assert_eq!(
            rd32(&gpio, 0x10) & (1 << 5),
            1 << 5,
            "released open-drain with a pull-up reads high"
        );
    }
}

#[cfg(test)]
mod nrf_pull_tests {
    use super::GpioPort;
    use crate::Peripheral;

    const IN: u64 = 0x510;
    fn pin_cnf(pin: u64) -> u64 {
        0x700 + 4 * pin
    }
    // PIN_CNF: DIR bit 0, INPUT bit 1 (0 = connected), PULL bits 3:2.
    const PULLDOWN: u32 = 1 << 2;
    const PULLUP: u32 = 3 << 2;

    /// The micro:bit V1 DAL's panic loop: `DigitalIn(P0_19)` with PullUp on
    /// the reset-button line, and `microbit_reset()` whenever it reads low.
    /// An undriven pad with a pull-up must read HIGH, or every panic reboots.
    #[test]
    fn undriven_input_with_pull_up_reads_high() {
        let mut g = GpioPort::new_nrf52(32);
        assert_eq!(g.read_u32(IN).unwrap() & (1 << 19), 0, "no pull: latch (0)");
        g.write_u32(pin_cnf(19), PULLUP).unwrap();
        assert_eq!(
            g.read_u32(IN).unwrap() & (1 << 19),
            1 << 19,
            "pull-up: high"
        );
        g.write_u32(pin_cnf(19), PULLDOWN).unwrap();
        assert_eq!(g.read_u32(IN).unwrap() & (1 << 19), 0, "pull-down: low");
    }

    /// A button on the pad beats the weak pull, in both directions.
    #[test]
    fn external_driver_beats_the_pull() {
        let mut g = GpioPort::new_nrf52(32);
        g.write_u32(pin_cnf(17), PULLUP).unwrap();
        assert!(g.set_gpio_input(17, false));
        assert_eq!(
            g.read_u32(IN).unwrap() & (1 << 17),
            0,
            "held low through the pull-up"
        );
        assert!(g.set_gpio_input(17, true));
        assert_eq!(g.read_u32(IN).unwrap() & (1 << 17), 1 << 17);
        g.write_u32(pin_cnf(17), PULLDOWN).unwrap();
        assert_eq!(
            g.read_u32(IN).unwrap() & (1 << 17),
            1 << 17,
            "held high through the pull-down"
        );
    }

    /// An output drives its pad whatever PULL says.
    #[test]
    fn output_ignores_the_pull() {
        let mut g = GpioPort::new_nrf52(32);
        g.write_u32(pin_cnf(3), 1 | PULLUP).unwrap(); // output
        g.write_u32(0x50C, 1 << 3).unwrap(); // OUTCLR
        assert_eq!(g.read_u32(IN).unwrap() & (1 << 3), 0);
    }
    /// A later PIN_CNF write must change the next IN read. The pull masks are
    /// cached off the per-instruction read, so a stale mask shows up here.
    #[test]
    fn pull_change_is_visible_on_the_next_read() {
        let mut g = GpioPort::new_nrf52(32);
        assert_eq!(g.read_u32(IN).unwrap() & (1 << 19), 0);
        g.write_u32(pin_cnf(19), PULLUP).unwrap();
        assert_eq!(g.read_u32(IN).unwrap() & (1 << 19), 1 << 19);
        g.write_u32(pin_cnf(19), 0).unwrap();
        assert_eq!(g.read_u32(IN).unwrap() & (1 << 19), 0, "pull disabled");
        g.write(pin_cnf(19), PULLUP as u8).unwrap();
        assert_eq!(
            g.read_u32(IN).unwrap() & (1 << 19),
            1 << 19,
            "a byte store of the pull field must update IN"
        );
    }

    /// P1 is 16 pins. A PIN_CNF write past that width is discarded, and the
    /// cached masks must not grow a phantom pull there.
    #[test]
    fn sixteen_pin_port_ignores_upper_pin_cnf() {
        let mut g = GpioPort::new_nrf52(16);
        g.write_u32(pin_cnf(15), PULLUP).unwrap();
        g.write_u32(pin_cnf(16), PULLUP).unwrap();
        let inn = g.read_u32(IN).unwrap();
        assert_eq!(inn & (1 << 15), 1 << 15);
        assert_eq!(inn & (1 << 16), 0);
    }

    /// nRF54L PIN_CNF lives at 0x080 and IN at 0x00C. The translated write is
    /// what refreshes the pull masks.
    #[test]
    fn nrf54l_pull_tracks_the_translated_pin_cnf() {
        let mut g = GpioPort::new_nrf54l(32);
        g.write_u32(0x080 + 4 * 5, PULLUP).unwrap();
        assert_eq!(g.read_u32(0x00C).unwrap() & (1 << 5), 1 << 5);
        g.write_u32(0x080 + 4 * 5, PULLDOWN).unwrap();
        assert_eq!(g.read_u32(0x00C).unwrap() & (1 << 5), 0);
    }
}

#[cfg(test)]
#[path = "gpio/nrf_pull_mask_tests.rs"]
mod nrf_pull_mask_tests;

#[cfg(test)]
mod efr32s2_tests {
    use super::{GpioMode, GpioPort, GpioRegisterLayout};
    use crate::Peripheral;

    fn s2() -> GpioPort {
        GpioPort::new_with_layout(GpioRegisterLayout::Efr32s2)
    }

    /// Silicon reset state (efr32mg26_gpio_port.h `_GPIO_P_*_RESETVALUE`):
    /// CTRL carries non-zero slewrate defaults, everything else is 0 — every
    /// pin DISABLED.
    #[test]
    fn efr32s2_reset_values() {
        let g = s2();
        assert_eq!(g.read_u32(0x00).unwrap(), 0x0040_0040, "CTRL reset");
        assert_eq!(g.read_u32(0x04).unwrap(), 0, "MODEL reset");
        assert_eq!(g.read_u32(0x0C).unwrap(), 0, "MODEH reset");
        assert_eq!(g.read_u32(0x10).unwrap(), 0, "DOUT reset");
        assert_eq!(g.read_u32(0x14).unwrap(), 0, "DIN reset");
    }

    /// DOUT drives the pin of a push-pull output, and DIN reads the pin —
    /// so DIN mirrors DOUT for PUSHPULL pins. This is the path the BRD2709A
    /// LEDs (PC08/PC09) take: MODEH nibbles 0/1 = PUSHPULL (0x4).
    #[test]
    fn efr32s2_dout_drives_din_for_push_pull_output() {
        let mut g = s2();
        // PC08/PC09 → MODEH nibbles 0 and 1 = PUSHPULL.
        g.write_u32(0x0C, 0x4 | (0x4 << 4)).unwrap();
        assert_eq!(g.gpio_routing(8).unwrap().mode, GpioMode::Output);
        assert_eq!(g.gpio_routing(9).unwrap().mode, GpioMode::Output);

        g.write_u32(0x10, 1 << 8).unwrap(); // DOUT: LED0 on
        assert_eq!(g.read_u32(0x10).unwrap() & (1 << 8), 1 << 8, "DOUT latch");
        assert_eq!(
            g.read_u32(0x14).unwrap() & (1 << 8),
            1 << 8,
            "DIN must report the driven HIGH level of a push-pull output"
        );
        assert_eq!(g.read_gpio_pad(8), Some(true));
        assert_eq!(g.read_gpio_pad(9), Some(false), "PC09 still drives LOW");
        assert_eq!(g.read_gpio_output(8), Some(true));

        g.write_u32(0x10, 0).unwrap(); // LEDs off
        assert_eq!(g.read_u32(0x14).unwrap() & (3 << 8), 0);
        assert_eq!(g.read_gpio_pad(8), Some(false));

        // Leaving push-pull must drop the driven level. The drive masks are
        // cached off the DIN read, so a stale mask would keep reporting DOUT.
        g.write_u32(0x10, 1 << 8).unwrap();
        g.write_u32(0x0C, 0).unwrap();
        assert_eq!(
            g.read_u32(0x14).unwrap() & (1 << 8),
            0,
            "DISABLED pin reads the latch, not the old DOUT"
        );
    }

    /// A DISABLED or INPUT pin ignores DOUT: its DIN bit is the latched
    /// external level, which is how buttons (PB00/PB01) are read.
    #[test]
    fn efr32s2_input_pin_reads_external_level_not_dout() {
        let mut g = s2();
        // PB00 left DISABLED (MODE 0); PB01 = INPUT (MODEL nibble 1 = 0x1).
        g.write_u32(0x04, 0x1 << 4).unwrap();
        assert_eq!(g.gpio_routing(0).unwrap().mode, GpioMode::Analog);
        assert_eq!(g.gpio_routing(1).unwrap().mode, GpioMode::Input);

        g.write_u32(0x10, 0x3).unwrap(); // DOUT writes must not move inputs
        assert_eq!(g.read_u32(0x14).unwrap() & 0x3, 0);

        // The outside world (a button) drives the pins through the input path.
        assert!(g.set_gpio_input(0, true));
        assert!(g.set_gpio_input(1, true));
        assert_eq!(g.read_u32(0x14).unwrap() & 0x3, 0x3, "DIN shows buttons");
        assert_eq!(g.read_gpio_input(0), Some(true));
        assert!(g.set_gpio_input(0, false));
        assert_eq!(g.read_u32(0x14).unwrap() & 0x3, 0x2);
    }

    /// WIREDOR is open-SOURCE and WIREDAND open-DRAIN
    /// (`_GPIO_P_MODEL_MODE0_*`, efr32mg26_gpio_port.h): WIREDOR drives only
    /// a 1, WIREDAND only a 0, a released WIREDORPULLDOWN pin sits low and a
    /// released WIREDANDPULLUP / WIREDANDALTPULLUP pin high.
    #[test]
    fn efr32s2_wired_or_drives_only_a_one_and_wired_and_only_a_zero() {
        let mut g = s2();
        // P0 WIREDOR, P1 WIREDORPULLDOWN, P2 WIREDAND, P3 WIREDANDPULLUP,
        // P4 WIREDANDALTPULLUP.
        g.write_u32(0x04, 0xE_A867).unwrap();
        g.write_u32(0x10, 0b1_1111).unwrap();
        // P0/P1 drive 1; P2 released (latched 0); P3/P4 released, pulled up.
        assert_eq!(g.read_u32(0x14).unwrap() & 0x1F, 0b1_1011);
        assert_eq!(g.read_gpio_pad(0), Some(true));
        g.write_u32(0x10, 0).unwrap();
        // P0 released (latched 0); P1 pulled down; P2..P4 drive 0.
        assert_eq!(g.read_u32(0x14).unwrap() & 0x1F, 0);
        // A released open-source pin reads what the outside world holds.
        assert!(g.set_gpio_input(0, true));
        assert_eq!(g.read_u32(0x14).unwrap() & 1, 1);
        // Something outside pulling a released WIREDANDPULLUP line low wins.
        g.write_u32(0x10, 1 << 3).unwrap();
        assert!(g.set_gpio_input(3, false));
        assert_eq!(
            g.read_u32(0x14).unwrap() >> 3 & 1,
            0,
            "wired-AND bus held low"
        );
    }

    /// DOUT is 16-bit on this part (GPIO_PORT_x_WIDTH = 0x10); DIN is
    /// read-only for firmware.
    #[test]
    fn efr32s2_dout_is_16_bit_and_din_ignores_writes() {
        let mut g = s2();
        g.write_u32(0x10, 0xFFFF_FFFF).unwrap();
        assert_eq!(g.read_u32(0x10).unwrap(), 0xFFFF, "DOUT masks to 16 bits");
        g.write_u32(0x14, 0xFFFF).unwrap();
        assert_eq!(g.read_u32(0x14).unwrap(), 0, "DIN store ignored");
    }

    /// Byte-granular MMIO must land in the same registers (the Peripheral
    /// byte path decomposes to read-modify-write per byte).
    #[test]
    fn efr32s2_byte_writes_compose() {
        let mut g = s2();
        g.write(0x0D, 0x04).unwrap(); // MODEH byte 1: pin 10 nibble = PUSHPULL
        g.write(0x11, 0x04).unwrap(); // DOUT byte 1: pin 10 high
        assert_eq!(g.gpio_routing(10).unwrap().mode, GpioMode::Output);
        assert_eq!(g.read_gpio_pad(10), Some(true));
    }
}

#[cfg(test)]
mod sam_port_tests {
    use super::{GpioMode, GpioPort, GpioRegisterLayout};
    use crate::Peripheral;

    fn port() -> GpioPort {
        GpioPort::new_with_layout(GpioRegisterLayout::SamPort)
    }

    /// WRCONFIG payload: `pins` within the half chosen by `hwsel`, PINCFG bits
    /// as named, and (when `pmux` is `Some`) that peripheral selection.
    fn wrconfig(pinmask: u16, hwsel: bool, pmuxen: bool, inen: bool, pmux: Option<u8>) -> u32 {
        let mut w = u32::from(pinmask);
        if pmuxen {
            w |= 1 << 16;
        }
        if inen {
            w |= 1 << 17;
        }
        if let Some(sel) = pmux {
            w |= (u32::from(sel) & 0xF) << 24;
            w |= 1 << 28; // WRPMUX
        }
        w |= 1 << 30; // WRPINCFG
        if hwsel {
            w |= 1 << 31;
        }
        w
    }

    /// SAM D21 PORT resets to all-zero: every pin an input, nothing muxed.
    #[test]
    fn sam_port_reset_values() {
        let g = port();
        for off in [0x00u64, 0x10, 0x20, 0x24, 0x30, 0x40] {
            assert_eq!(g.read_u32(off).unwrap(), 0, "offset {off:#x} reset");
        }
    }

    /// ⚠️ The regression this family is most exposed to: DIRSET/DIRCLR/DIRTGL
    /// are aliases, not registers. Silicon reads all four back as DIR. A model
    /// that stored them separately reads back the last write MASK, so a driver
    /// that sets a pin through DIRSET and then read-modify-writes DIR loses
    /// every other pin on the port.
    #[test]
    fn dir_aliases_all_read_back_as_dir() {
        let mut g = port();
        g.write_u32(0x08, 1 << 17).unwrap(); // DIRSET pin 17
        for alias in [0x00u64, 0x04, 0x08, 0x0C] {
            assert_eq!(
                g.read_u32(alias).unwrap(),
                1 << 17,
                "alias {alias:#x} must read DIR"
            );
        }
        g.write_u32(0x04, 1 << 17).unwrap(); // DIRCLR
        assert_eq!(g.read_u32(0x00).unwrap(), 0);
        g.write_u32(0x0C, 1 << 3).unwrap(); // DIRTGL
        assert_eq!(g.read_u32(0x00).unwrap(), 1 << 3);
    }

    /// Same contract on the OUT side, and OUTTGL is how the Arduino SAMD core
    /// blinks.
    #[test]
    fn out_aliases_all_read_back_as_out() {
        let mut g = port();
        g.write_u32(0x18, 1 << 5).unwrap(); // OUTSET
        for alias in [0x10u64, 0x14, 0x18, 0x1C] {
            assert_eq!(g.read_u32(alias).unwrap(), 1 << 5, "alias {alias:#x}");
        }
        g.write_u32(0x1C, 1 << 5).unwrap(); // OUTTGL
        assert_eq!(g.read_u32(0x10).unwrap(), 0);
    }

    /// `digitalRead()` on an OUTPUT pin must see what the port drives, not a
    /// separate input latch stuck at 0. PA17 is the Arduino Zero LED.
    #[test]
    fn in_reads_back_what_an_output_pin_drives() {
        let mut g = port();
        g.write_u32(0x08, 1 << 17).unwrap(); // DIRSET PA17
        g.write_u32(0x18, 1 << 17).unwrap(); // OUTSET PA17
        assert_eq!(g.read_u32(0x20).unwrap() & (1 << 17), 1 << 17, "IN");
        assert_eq!(g.read_gpio_pad(17), Some(true));
        assert_eq!(g.gpio_routing(17).unwrap().mode, GpioMode::Output);
    }

    /// An external driver (button, sensor) moves only the pins the port is not
    /// driving — otherwise a shorted output would read the world instead of
    /// itself.
    #[test]
    fn external_input_reaches_only_undriven_pins() {
        let mut g = port();
        g.write_u32(0x08, 1 << 2).unwrap(); // pin 2 is an output
        assert!(g.set_gpio_input(2, true));
        assert!(g.set_gpio_input(3, true));
        assert_eq!(g.read_u32(0x20).unwrap() & (1 << 2), 0, "output wins on 2");
        assert_eq!(g.read_u32(0x20).unwrap() & (1 << 3), 1 << 3, "input on 3");
    }

    /// WRCONFIG is the only path ASF and the Arduino SAMD core take to a
    /// PINCFG byte. PINMASK selects within the half HWSEL picks.
    #[test]
    fn wrconfig_writes_pincfg_for_the_masked_pins_only() {
        let mut g = port();
        // Pins 4 and 6, low half, INEN set.
        g.write_u32(
            0x28,
            wrconfig((1 << 4) | (1 << 6), false, false, true, None),
        )
        .unwrap();
        let pincfg = |g: &GpioPort, pin: u64| {
            (g.read_u32(0x40 + (pin & !3)).unwrap() >> ((pin % 4) * 8)) & 0xFF
        };
        assert_eq!(pincfg(&g, 4), 0x02, "PINCFG4.INEN");
        assert_eq!(pincfg(&g, 6), 0x02, "PINCFG6.INEN");
        assert_eq!(pincfg(&g, 5), 0x00, "PINCFG5 untouched");
    }

    /// HWSEL shifts the same 16-bit PINMASK onto pins 16..31. Getting this
    /// wrong configures the wrong pad and says nothing about it.
    #[test]
    fn wrconfig_hwsel_selects_the_high_half() {
        let mut g = port();
        g.write_u32(0x28, wrconfig(1 << 1, true, false, true, None))
            .unwrap();
        let pincfg17 = (g.read_u32(0x40 + 16).unwrap() >> 8) & 0xFF;
        assert_eq!(pincfg17, 0x02, "PINCFG17 via HWSEL");
        assert_eq!(g.read_u32(0x40).unwrap(), 0, "low half untouched");
    }

    /// PMUX packs two pins per byte — even pin in PMUXE (bits 3:0), odd in
    /// PMUXO (bits 7:4). Writing the wrong nibble mutes the neighbouring pad.
    #[test]
    fn wrconfig_pmux_lands_in_the_even_or_odd_nibble() {
        let mut g = port();
        // Pin 10 (even) → PMUX[5].PMUXE = C (2). Pin 11 (odd) → PMUX[5].PMUXO.
        g.write_u32(0x28, wrconfig(1 << 10, false, true, true, Some(2)))
            .unwrap();
        let pmux5 = (g.read_u32(0x34).unwrap() >> 8) & 0xFF;
        assert_eq!(pmux5, 0x02, "even pin writes the low nibble");

        g.write_u32(0x28, wrconfig(1 << 11, false, true, true, Some(3)))
            .unwrap();
        let pmux5 = (g.read_u32(0x34).unwrap() >> 8) & 0xFF;
        assert_eq!(pmux5, 0x32, "odd pin writes the high nibble, even survives");
    }

    /// A pad handed to a peripheral is not the port's to report a level for,
    /// and the routing names the datasheet's own function letter.
    #[test]
    fn a_muxed_pad_reports_af_and_no_level() {
        let mut g = port();
        g.write_u32(0x08, 1 << 10).unwrap(); // DIR set — irrelevant once muxed
        g.write_u32(0x28, wrconfig(1 << 10, false, true, true, Some(2)))
            .unwrap();
        let routing = g.gpio_routing(10).unwrap();
        assert_eq!(routing.mode, GpioMode::Af);
        assert_eq!(routing.func.as_deref(), Some("PMUX_C"));
        assert_eq!(g.read_gpio_pad(10), None, "the peripheral owns the wire");
    }

    /// Clearing PMUXEN hands the pad back to the port — the selection left in
    /// PMUX must not keep claiming it.
    #[test]
    fn clearing_pmuxen_hands_the_pad_back_to_the_port() {
        let mut g = port();
        g.write_u32(0x28, wrconfig(1 << 10, false, true, true, Some(2)))
            .unwrap();
        assert_eq!(g.gpio_routing(10).unwrap().mode, GpioMode::Af);
        g.write_u32(0x28, wrconfig(1 << 10, false, false, true, None))
            .unwrap();
        assert_eq!(g.gpio_routing(10).unwrap().mode, GpioMode::Input);
        assert_eq!(g.gpio_routing(10).unwrap().func, None);
    }

    /// WRCONFIG is write-only on silicon; it must not read back as state.
    #[test]
    fn wrconfig_is_write_only() {
        let mut g = port();
        g.write_u32(0x28, wrconfig(0xFFFF, false, true, true, Some(2)))
            .unwrap();
        assert_eq!(g.read_u32(0x28).unwrap(), 0);
    }

    /// IN is read-only for firmware, exactly as on silicon.
    #[test]
    fn firmware_cannot_store_to_in() {
        let mut g = port();
        g.write_u32(0x20, 0xFFFF_FFFF).unwrap();
        assert_eq!(g.read_u32(0x20).unwrap(), 0);
    }
}

#[cfg(test)]
mod nrf52_pad_latch_tests {
    use super::{GpioPort, NRF52_GPIO_PAD_LATCH};
    use crate::Peripheral;

    /// A pad owner (GPIOTE in Task mode) latches ONE pin. Before this op it
    /// wrote the whole IN word from a zeroed shadow, which reset every other
    /// pin's latched external level: the micro:bit V2 buttons (held released
    /// = high by the board model) read "pressed" after CODAL's first GPIOTE
    /// drive, and the runtime took its buttons-held boot path.
    #[test]
    fn a_pad_latch_moves_only_its_own_pin() {
        let mut gpio = GpioPort::new_nrf52(32);
        // Button A: input, no pull, held high from outside (a released
        // active-low button with the board's pull-up).
        assert!(gpio.set_gpio_input(14, true));
        assert_eq!(gpio.read_gpio_pad(14), Some(true));

        // GPIOTE latches column P0.28 high, then low.
        gpio.write_u32(NRF52_GPIO_PAD_LATCH, 28 | 1 << 8).unwrap();
        assert_eq!(
            gpio.read_u32(0x510).unwrap() >> 28 & 1,
            1,
            "P0.28 latched high"
        );
        assert_eq!(
            gpio.read_gpio_pad(14),
            Some(true),
            "the button keeps its level"
        );
        gpio.write_u32(NRF52_GPIO_PAD_LATCH, 28).unwrap();
        assert_eq!(
            gpio.read_u32(0x510).unwrap() >> 28 & 1,
            0,
            "P0.28 latched low"
        );
        assert_eq!(
            gpio.read_gpio_pad(14),
            Some(true),
            "and keeps it after a clear"
        );
    }
}

/// A chip's internal pull is part of its own output stage
/// ([`crate::pins::PinPort::driver`]): a net member's drive
/// ([`crate::pins::own_drive`]) shows it as a weak level, while a probe on the
/// pad ([`crate::pins::probe_drive`], the four-state trace) keeps reporting
/// high-Z, so ordinary pin traces do not change. The ATmega port's pull-up is
/// checked here too, next to the other families.
#[cfg(test)]
mod net_pull_tests {
    use super::{GpioPort, GpioRegisterLayout};
    use crate::logic_capture::PadDrive;
    use crate::peripherals::avr_gpio::AvrGpioPort;
    use crate::pins::own_drive;
    use crate::Peripheral;

    fn v2() -> GpioPort {
        GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)
    }

    #[test]
    fn stm32_v2_pupdr_is_a_weak_own_drive_and_high_z_to_a_probe() {
        let mut g = v2();
        g.write_u32(0x0C, 0b01 | (0b10 << 2)).unwrap(); // PA0 up, PA1 down
        assert_eq!(g.read_gpio_pad_drive(0), Some(PadDrive::HighZ), "probe");
        assert_eq!(own_drive(&g, 0), Some(PadDrive::PullUp));
        assert_eq!(own_drive(&g, 1), Some(PadDrive::PullDown));
        assert_eq!(own_drive(&g, 2), Some(PadDrive::HighZ), "no pull");
        // The level the net feeds back does not hide the pull.
        g.set_gpio_input(0, false);
        assert_eq!(own_drive(&g, 0), Some(PadDrive::PullUp));
        // Analog mode disconnects the pulls.
        g.write_u32(0x00, 0b11).unwrap();
        assert_eq!(own_drive(&g, 0), Some(PadDrive::HighZ));
    }

    #[test]
    fn stm32_v2_released_open_drain_shows_its_pull() {
        let mut g = v2();
        g.write_u32(0x04, 1 << 4).unwrap(); // OTYPER: open-drain
        g.write_u32(0x0C, 0b01 << 8).unwrap(); // pull-up
        g.write_u32(0x00, 0b01 << 8).unwrap(); // output, ODR = 0
        assert_eq!(own_drive(&g, 4), Some(PadDrive::Driven));
        g.write_u32(0x14, 1 << 4).unwrap(); // release
        assert_eq!(own_drive(&g, 4), Some(PadDrive::PullUp));
    }

    #[test]
    fn stm32_f1_input_pull_follows_odr() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Stm32F1);
        // PA1 input with pull (CNF 10, MODE 00), PA2 floating input (reset).
        g.write_u32(0x00, 0x4444_4484).unwrap();
        g.write_u32(0x0C, 1 << 1).unwrap();
        assert_eq!(own_drive(&g, 1), Some(PadDrive::PullUp));
        g.write_u32(0x0C, 0).unwrap();
        assert_eq!(own_drive(&g, 1), Some(PadDrive::PullDown));
        assert_eq!(own_drive(&g, 2), Some(PadDrive::HighZ));
    }

    #[test]
    fn nrf52_pin_cnf_pull_on_an_input() {
        let mut g = GpioPort::new_with_layout(GpioRegisterLayout::Nrf52);
        g.write_u32(0x700 + 3 * 4, 3 << 2).unwrap(); // PULL = up
        assert_eq!(own_drive(&g, 3), Some(PadDrive::PullUp));
        g.write_u32(0x700 + 3 * 4, 1 << 2).unwrap(); // PULL = down
        assert_eq!(own_drive(&g, 3), Some(PadDrive::PullDown));
    }

    #[test]
    fn atmega_input_with_port_bit_set_is_a_pull_up() {
        let mut p = AvrGpioPort::new();
        assert_eq!(own_drive(&p, 5), Some(PadDrive::HighZ));
        p.write(2, 1 << 5).unwrap(); // PORT bit: pull-up on (DDR = 0)
        assert_eq!(own_drive(&p, 5), Some(PadDrive::PullUp));
        assert_eq!(p.read_gpio_pad_drive(5), Some(PadDrive::HighZ), "probe");
        p.write(1, 1 << 5).unwrap(); // DDR: now an output driving 1
        assert_eq!(own_drive(&p, 5), Some(PadDrive::Driven));
        assert_eq!(own_drive(&p, 8), None, "an 8-bit port has no pad 8");
    }
}

#[cfg(test)]
mod efm32s0_tests {
    use super::{GpioPort, GpioRegisterLayout};
    use crate::Peripheral;

    const MODEL: u64 = 0x04;
    const MODEH: u64 = 0x08;
    const DOUT: u64 = 0x0C;
    const DOUTSET: u64 = 0x10;
    const DOUTCLR: u64 = 0x14;
    const DOUTTGL: u64 = 0x18;
    const DIN: u64 = 0x1C;
    const PINLOCKN: u64 = 0x20;

    fn port() -> GpioPort {
        GpioPort::new_with_layout(GpioRegisterLayout::Efm32s0)
    }

    #[test]
    fn set_clear_toggle_words_act_on_dout_and_read_zero() {
        let mut p = port();
        p.write_u32(MODEH, 0x0000_4444).unwrap(); // PE8..PE11 push-pull (STK3700 LEDs: PE2/PE3)
        p.write_u32(DOUTSET, 0x0F00).unwrap();
        assert_eq!(p.read_u32(DOUT).unwrap(), 0x0F00);
        p.write_u32(DOUTCLR, 0x0300).unwrap();
        assert_eq!(p.read_u32(DOUT).unwrap(), 0x0C00);
        p.write_u32(DOUTTGL, 0x0500).unwrap();
        assert_eq!(p.read_u32(DOUT).unwrap(), 0x0900);
        // Push-pull outputs read back through DIN.
        assert_eq!(p.read_u32(DIN).unwrap() & 0x0F00, 0x0900);
        for off in [DOUTSET, DOUTCLR, DOUTTGL] {
            assert_eq!(p.read_u32(off).unwrap(), 0, "offset {off:#x} is write-only");
        }
        assert_eq!(p.register_layout(), GpioRegisterLayout::Efm32s0);
        assert_eq!(p.odr_offset(), DOUT);
        assert_eq!(p.idr_offset(), DIN);
    }

    #[test]
    fn disabled_pins_read_zero_even_when_driven_from_outside() {
        let mut p = port();
        // Reset mode is DISABLED for every pin: the input buffer is off.
        assert!(p.set_gpio_input(0, true));
        assert_eq!(p.read_u32(DIN).unwrap() & 1, 0);
        p.write_u32(MODEL, 0x1).unwrap(); // INPUT
        assert_eq!(p.read_u32(DIN).unwrap() & 1, 1);
    }

    #[test]
    fn wired_or_drives_only_a_one_and_wired_and_only_a_zero() {
        let mut p = port();
        // PA0 WIREDOR, PA1 WIREDORPULLDOWN, PA2 WIREDAND, PA3 WIREDANDPULLUP.
        p.write_u32(MODEL, 0xA867).unwrap();
        p.write_u32(DOUT, 0b1111).unwrap();
        // PA0/PA1 drive 1; PA2 released (latched 0); PA3 released, pulled up.
        assert_eq!(p.read_u32(DIN).unwrap() & 0xF, 0b1011);
        p.write_u32(DOUT, 0b0000).unwrap();
        // PA0 released (latched 0); PA1 pulled down; PA2/PA3 drive 0.
        assert_eq!(p.read_u32(DIN).unwrap() & 0xF, 0b0000);
        // A released open-source pin reads what the outside world holds.
        assert!(p.set_gpio_input(0, true));
        assert_eq!(p.read_u32(DIN).unwrap() & 1, 1);
    }

    #[test]
    fn input_pull_follows_dout_until_something_outside_holds_the_pin() {
        let mut p = port();
        p.write_u32(MODEL, 0x2 << 4).unwrap(); // PA1 INPUTPULL
        p.write_u32(DOUTSET, 1 << 1).unwrap();
        assert_eq!(p.read_u32(DIN).unwrap() >> 1 & 1, 1, "pull-up");
        assert!(p.set_gpio_input(1, false));
        assert_eq!(
            p.read_u32(DIN).unwrap() >> 1 & 1,
            0,
            "button to ground wins"
        );
        p.write_u32(DOUTCLR, 1 << 1).unwrap();
        p.write_u32(MODEL, 0x1 << 4).unwrap();
        assert_eq!(p.read_u32(DIN).unwrap() >> 1 & 1, 0);
    }

    #[test]
    fn pinlockn_only_clears() {
        let mut p = port();
        assert_eq!(p.read_u32(PINLOCKN).unwrap(), 0xFFFF);
        p.write_u32(PINLOCKN, 0xFFFE).unwrap();
        p.write_u32(PINLOCKN, 0xFFFF).unwrap();
        assert_eq!(p.read_u32(PINLOCKN).unwrap(), 0xFFFE);
    }
    /// Series 1 (efm32pg1b_gpio_p.h): 0x10/0x14 are RESERVED0, so a write
    /// there must not move DOUT; OVTDIS lives at 0x28; CTRL resets to
    /// 0x00500050 under mask 0x10711071. The rest is the Series-0 port.
    #[test]
    fn series1_map_has_no_set_clear_words_and_adds_ovtdis() {
        let mut p = GpioPort::new_with_layout(GpioRegisterLayout::Efm32s1);
        assert_eq!(p.register_layout(), GpioRegisterLayout::Efm32s1);
        assert_eq!(p.odr_offset(), DOUT);
        assert_eq!(p.idr_offset(), DIN);
        assert_eq!(p.read_u32(0x00).unwrap(), 0x0050_0050);
        p.write_u32(0x00, 0xFFFF_FFFF).unwrap();
        assert_eq!(p.read_u32(0x00).unwrap(), 0x1071_1071);

        p.write_u32(MODEL, 0x4).unwrap(); // PA0 push-pull
        p.write_u32(DOUT, 0).unwrap();
        p.write_u32(0x10, 1).unwrap(); // reserved, not DOUTSET
        assert_eq!(p.read_u32(DOUT).unwrap(), 0);
        p.write_u32(DOUT, 1).unwrap();
        p.write_u32(0x14, 1).unwrap(); // reserved, not DOUTCLR
        assert_eq!(p.read_u32(DOUT).unwrap(), 1);
        p.write_u32(DOUTTGL, 1).unwrap();
        assert_eq!(p.read_u32(DOUT).unwrap(), 0);
        assert_eq!(p.read_u32(DIN).unwrap() & 1, 0);

        assert_eq!(p.read_u32(0x28).unwrap(), 0);
        p.write_u32(0x28, 0xFFFF_FFFF).unwrap();
        assert_eq!(p.read_u32(0x28).unwrap(), 0xFFFF);
        // Series 0 has no OVTDIS.
        let mut s0 = port();
        s0.write_u32(0x28, 0xFFFF).unwrap();
        assert_eq!(s0.read_u32(0x28).unwrap(), 0);
    }
}
