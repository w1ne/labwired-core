// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266 pads: GPIO0..15 (`0x6000_0300`), their IO_MUX words
//! (`0x6000_0800`), and GPIO16 in the RTC block (`0x6000_0700`).
//!
//! Register layout (`esp8266_peri.h`):
//!
//! | window | off | reg | behaviour |
//! |---|---|---|---|
//! | gpio | 0x00/04/08 | GPO / GPOS / GPOC | output latch, W1TS, W1TC |
//! | gpio | 0x0C/10/14 | GPE / GPES / GPEC | output enable, W1TS, W1TC |
//! | gpio | 0x18 | GPI | pad levels (RO) |
//! | gpio | 0x1C/20/24 | GPIE / GPIES / GPIEC | interrupt status, W1TS, W1TC |
//! | gpio | 0x28 + 4n | GPCn | `GPCI` int type b9:7, `GPCD` open drain b2 |
//! | io_mux | see [`gpf_offset`] | GPFn | `GPFPU` b7 pull-up, `GPFPD` b6 pull-down |
//! | rtc | 0x68 / 0x74 / 0x8C | GP16O / GP16E / GP16I | GPIO16 out, enable, in |
//! | rtc | 0xA0 | GPF16 | `GP16FPD` b3 pull-down |
//!
//! The three windows are separate bus entries over ONE [`PadBank`], so a pull
//! set through IO_MUX and an output driven through the RTC block land on the
//! same pad the `gpio` window reports through [`PinPort`]. The bank resolves
//! each pad from its own drive (enable, latch, open drain), its pull and what
//! the outside presents, so `GPI` reads a driven output back, an external
//! level when released, and HIGH for a floating `INPUT_PULLUP` pad.
//!
//! GPIO interrupts (`GPCI` 1 rising, 2 falling, 3 any, 4 low, 5 high) latch
//! `GPIE`; CPU line 4 is high while `GPIE` is non-zero.

use super::GPIO_INUM;
use crate::cycle_clock::CycleClock;
use crate::peripherals::device::GpioObserver;
use crate::peripherals::esp_gpio_net::IrqLevelWatch;
use crate::pins::{External, InputChange, PadDriver, PadWatch, PinPort, Pull};
use crate::{Peripheral, PeripheralTickResult, SimResult};
use std::sync::{Arc, Mutex, MutexGuard};

/// GPIO0..GPIO16.
pub const PAD_COUNT: u8 = 17;

const GPO: u64 = 0x00;
const GPOS: u64 = 0x04;
const GPOC: u64 = 0x08;
const GPE: u64 = 0x0C;
const GPES: u64 = 0x10;
const GPEC: u64 = 0x14;
const GPI: u64 = 0x18;
const GPIE: u64 = 0x1C;
const GPIES: u64 = 0x20;
const GPIEC: u64 = 0x24;
const GPC0: u64 = 0x28;

const GP16O: u64 = 0x68;
const GP16E: u64 = 0x74;
const GP16I: u64 = 0x8C;
const GPC16: u64 = 0x90;
const GPF16: u64 = 0xA0;

const GPCD_OPEN_DRAIN: u32 = 1 << 2;
const GPFPD: u32 = 1 << 6;
const GPFPU: u32 = 1 << 7;
const GP16FPD: u32 = 1 << 3;

/// IO_MUX word of GPIO `pin` (0..15), relative to `0x6000_0800`.
pub fn gpf_offset(pin: u8) -> u64 {
    const OFFS: [u64; 16] = [
        0x34, 0x18, 0x38, 0x14, 0x3C, 0x40, 0x1C, 0x20, 0x24, 0x28, 0x2C, 0x30, 0x04, 0x08, 0x0C,
        0x10,
    ];
    OFFS[(pin & 0xF) as usize]
}

/// Every pad register, the outside world, observers and the logic watch.
#[derive(Default)]
pub struct PadBank {
    gpo: u32,
    gpe: u32,
    status: u32,
    gpc: [u32; 16],
    gpf: [u32; 16],
    gp16o: u32,
    gp16e: u32,
    gpc16: u32,
    gpf16: u32,
    mux_other: std::collections::BTreeMap<u64, u32>,
    rtc_other: std::collections::BTreeMap<u64, u32>,
    wire: wire::Wire,
    ext_mask: u32,
    ext_level: u32,
    observers: Vec<Arc<dyn GpioObserver>>,
    watch: Option<PadWatch>,
    clock: CycleClock,
}

impl std::fmt::Debug for PadBank {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PadBank")
            .field("gpo", &self.gpo)
            .field("gpe", &self.gpe)
            .field("levels", &self.levels())
            .finish()
    }
}

/// Shared handle the three windows hold.
pub type SharedPads = Arc<Mutex<PadBank>>;

fn lock(pads: &SharedPads) -> MutexGuard<'_, PadBank> {
    pads.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl PadBank {
    fn bit(pin: u8) -> u32 {
        1 << pin
    }

    fn pull(&self, pin: u8) -> Pull {
        let (up, down) = if pin == 16 {
            (false, self.gpf16 & GP16FPD != 0)
        } else {
            let f = self.gpf[pin as usize];
            (f & GPFPU != 0, f & GPFPD != 0)
        };
        match (up, down) {
            (true, _) => Pull::Up,
            (false, true) => Pull::Down,
            _ => Pull::None,
        }
    }

    fn pad_driver(&self, pin: u8) -> PadDriver {
        let (enabled, out, open_drain) = if pin == 16 {
            (self.gp16e & 1 != 0, self.gp16o & 1 != 0, false)
        } else {
            let b = Self::bit(pin);
            (
                self.gpe & b != 0,
                self.gpo & b != 0,
                self.gpc[pin as usize] & GPCD_OPEN_DRAIN != 0,
            )
        };
        let driver = if enabled {
            PadDriver::output(out, open_drain)
        } else {
            PadDriver::OFF
        };
        driver.with_pull(self.pull(pin))
    }

    fn ext(&self, pin: u8) -> External {
        let b = Self::bit(pin);
        if pin == wire::SDA && self.wire.sda_low {
            External::Level(false)
        } else if self.ext_mask & b == 0 {
            External::Released
        } else {
            External::Level(self.ext_level & b != 0)
        }
    }

    /// Resolved pad level; a floating pad reads 0.
    fn pad_level(&self, pin: u8) -> bool {
        crate::pins::resolve(self.pad_driver(pin), self.ext(pin))
            .level
            .unwrap_or(false)
    }

    /// Bit `n` = level of GPIOn, for n in 0..=16.
    pub fn levels(&self) -> u32 {
        (0..PAD_COUNT).fold(0, |acc, p| acc | (u32::from(self.pad_level(p)) << p))
    }

    /// Latch `GPIE` for GPIO0..15 from a level change `before -> after`, and
    /// the level-type requests that hold now.
    fn latch_interrupts(&mut self, before: u32, after: u32) {
        for pin in 0..16u8 {
            let b = Self::bit(pin);
            let (was, now) = (before & b != 0, after & b != 0);
            let hit = match (self.gpc[pin as usize] >> 7) & 7 {
                1 => !was && now,
                2 => was && !now,
                3 => was != now,
                4 => !now,
                5 => now,
                _ => false,
            };
            if hit {
                self.status |= b;
            }
        }
    }

    fn irq_line(&self) -> bool {
        self.status & 0xFFFF != 0
    }

    /// Apply `f`, then publish what moved: logic watch, `GPIE` latches and,
    /// for firmware writes (`notify`), the GPIO observers.
    fn mutate(&mut self, notify: bool, f: impl FnOnce(&mut Self)) {
        crate::pins::watch_begin(self);
        let before = self.levels();
        f(self);
        let mut after = self.levels();
        if self.wire.attached() && before != after {
            self.wire.edge(before, after);
            after = self.levels();
        }
        self.latch_interrupts(before, after);
        crate::pins::watch_end(self);
        if notify && before != after && !self.observers.is_empty() {
            let cycle = self.clock.now();
            for pin in 0..PAD_COUNT {
                let b = Self::bit(pin);
                if (before ^ after) & b != 0 {
                    for obs in &self.observers {
                        obs.on_pin_change(pin, before & b != 0, after & b != 0, cycle);
                    }
                }
            }
        }
    }

    fn gpio_read(&self, off: u64) -> u32 {
        match off {
            GPO => self.gpo,
            GPE => self.gpe,
            GPI => self.levels() & 0xFFFF,
            GPIE => self.status,
            o if (GPC0..GPC0 + 64).contains(&o) => self.gpc[((o - GPC0) / 4) as usize],
            _ => 0,
        }
    }

    fn gpio_write(&mut self, off: u64, v: u32) {
        let v16 = v & 0xFFFF;
        self.mutate(true, |s| match off {
            GPO => s.gpo = v16,
            GPOS => s.gpo |= v16,
            GPOC => s.gpo &= !v16,
            GPE => s.gpe = v16,
            GPES => s.gpe |= v16,
            GPEC => s.gpe &= !v16,
            GPIE => s.status = v16,
            GPIES => s.status |= v16,
            GPIEC => s.status &= !v16,
            o if (GPC0..GPC0 + 64).contains(&o) => s.gpc[((o - GPC0) / 4) as usize] = v,
            _ => {}
        });
    }

    fn mux_read(&self, off: u64) -> u32 {
        match (0..16u8).find(|&p| gpf_offset(p) == off) {
            Some(p) => self.gpf[p as usize],
            None => self.mux_other.get(&off).copied().unwrap_or(0),
        }
    }

    fn mux_write(&mut self, off: u64, v: u32) {
        self.mutate(true, |s| match (0..16u8).find(|&p| gpf_offset(p) == off) {
            Some(p) => s.gpf[p as usize] = v,
            None => {
                s.mux_other.insert(off, v);
            }
        });
    }

    fn rtc_read(&self, off: u64) -> u32 {
        match off {
            GP16O => self.gp16o,
            GP16E => self.gp16e,
            GP16I => u32::from(self.pad_level(16)),
            GPC16 => self.gpc16,
            GPF16 => self.gpf16,
            _ => self.rtc_other.get(&off).copied().unwrap_or(0),
        }
    }

    fn rtc_write(&mut self, off: u64, v: u32) {
        self.mutate(true, |s| match off {
            GP16O => s.gp16o = v & 1,
            GP16E => s.gp16e = v & 1,
            GPC16 => s.gpc16 = v,
            GPF16 => s.gpf16 = v,
            GP16I => {}
            _ => {
                s.rtc_other.insert(off, v);
            }
        });
    }
}

impl PinPort for PadBank {
    fn pin_count(&self) -> u8 {
        PAD_COUNT
    }
    fn driver(&self, pin: u8) -> Option<PadDriver> {
        (pin < PAD_COUNT).then(|| self.pad_driver(pin))
    }
    fn external(&self, pin: u8) -> External {
        if pin < PAD_COUNT {
            self.ext(pin)
        } else {
            External::Released
        }
    }
    fn set_external(&mut self, pin: u8, ext: External) -> Option<InputChange> {
        if pin >= PAD_COUNT {
            return None;
        }
        let before = self.pad_level(pin);
        self.mutate(false, |s| {
            let b = Self::bit(pin);
            match ext {
                External::Released => s.ext_mask &= !b,
                External::Level(level) => {
                    s.ext_mask |= b;
                    if level {
                        s.ext_level |= b;
                    } else {
                        s.ext_level &= !b;
                    }
                }
            }
        });
        Some(InputChange {
            before,
            after: self.pad_level(pin),
        })
    }
    fn input(&self, pin: u8) -> Option<bool> {
        (pin < PAD_COUNT).then(|| self.pad_level(pin))
    }
    fn install_watch(&mut self, watch: Option<PadWatch>) -> bool {
        self.watch = watch;
        true
    }
    fn take_watch(&mut self) -> Option<PadWatch> {
        self.watch.take()
    }
    fn put_watch(&mut self, watch: PadWatch) {
        self.watch = Some(watch);
    }
}

mod windows;
mod wire;
pub use windows::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_reads_back_and_pullup_floats_high() {
        let (mut g, mut mux, _rtc) = new_pad_windows();
        g.write_u32(GPES, 1 << 14).unwrap();
        g.write_u32(GPOS, 1 << 14).unwrap();
        assert_eq!(g.read_u32(GPI).unwrap() & (1 << 14), 1 << 14);
        assert_eq!(g.read_u32(GPI).unwrap() & 1, 0, "GPIO0 floats low");
        mux.write_u32(gpf_offset(0), GPFPU).unwrap();
        assert_eq!(g.read_u32(GPI).unwrap() & 1, 1, "INPUT_PULLUP reads high");
        g.set_external(0, External::Level(false));
        assert_eq!(g.read_u32(GPI).unwrap() & 1, 0, "button pulls it low");
    }

    #[test]
    fn open_drain_releases_high_and_drives_low() {
        let (mut g, mut mux, _rtc) = new_pad_windows();
        mux.write_u32(gpf_offset(4), GPFPU).unwrap();
        g.write_u32(GPC0 + 4 * 4, GPCD_OPEN_DRAIN).unwrap();
        g.write_u32(GPES, 1 << 4).unwrap();
        g.write_u32(GPOS, 1 << 4).unwrap();
        assert_eq!(g.driver(4), Some(PadDriver::released(Pull::Up)));
        g.set_external(4, External::Level(false));
        assert_eq!(
            g.read_u32(GPI).unwrap() & (1 << 4),
            0,
            "slave holds SDA low"
        );
        g.set_external(4, External::Released);
        g.write_u32(GPOC, 1 << 4).unwrap();
        assert_eq!(
            g.driver(4),
            Some(PadDriver::drive(false).with_pull(Pull::Up))
        );
    }

    #[test]
    fn gpio16_lives_in_the_rtc_window() {
        let (g, _mux, mut rtc) = new_pad_windows();
        rtc.write_u32(GP16E, 1).unwrap();
        rtc.write_u32(GP16O, 1).unwrap();
        assert_eq!(g.input(16), Some(true));
        assert_eq!(rtc.read_u32(GP16I).unwrap(), 1);
        assert_eq!(g.read_gpio_is_output(16), Some(true));
    }

    #[test]
    fn falling_edge_latches_status_and_raises_line_4() {
        let (mut g, mut mux, _rtc) = new_pad_windows();
        mux.write_u32(gpf_offset(0), GPFPU).unwrap();
        g.write_u32(GPC0, 2 << 7).unwrap();
        assert!(g.tick().explicit_irqs.is_none());
        g.set_external(0, External::Level(false));
        assert_eq!(g.read_u32(GPIE).unwrap(), 1);
        assert_eq!(g.tick().explicit_irqs, Some(vec![GPIO_INUM]));
        g.write_u32(GPIEC, 1).unwrap();
        assert!(g.tick().explicit_irqs.is_none());
    }
}
