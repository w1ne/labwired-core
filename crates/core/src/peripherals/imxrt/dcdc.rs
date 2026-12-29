// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! i.MX RT1060 and RT1176 DC-DC converter. RT1060 (DCDC, `0x4008_0000`, IMXRT1060RM §18).
//!
//! `REG0.STS_DC_OK` (bit 31) reports the output in regulation. It drops when
//! the target voltage (`REG3.TRG`, or `REG3.TARGET_LP`) changes and rises
//! again after the output has slewed to it; the SDK's clock bring-up raises
//! VDD_SOC before switching to 600 MHz and spins on this bit.
//! RT1176 places CTRL0/1 first and adjusts VDD1P0 through CTRL1.
//! Both use the same nominal settling delay, not calibrated silicon timing.

use super::{byte_of, Timebase};
use crate::{Peripheral, SimResult};
use std::any::Any;

/// Output settling time after a target change (DCDC step ramp, RM §18.5).
const SETTLE_US: u64 = 20;

const REG0: u32 = 0x0;
const REG3: u32 = 0xC;
const STS_DC_OK: u32 = 1 << 31;
/// REG3 fields that change the regulated voltage: TRG[4:0], TARGET_LP[10:8].
const TARGET_FIELDS: u32 = 0x1F | (0x7 << 8);

#[derive(Debug)]
pub struct ImxrtDcdc {
    regs: [u32; 6],
    status_offset: u32,
    target_offset: u32,
    target_mask: u32,
    ok_at: u64,
    time: Timebase,
}

impl Default for ImxrtDcdc {
    fn default() -> Self {
        Self::new()
    }
}

impl ImxrtDcdc {
    pub fn new() -> Self {
        Self {
            regs: [0x1403_0111, 0x111B_A29C, 0x0000_4009, 0x0000_010E, 0, 0],
            status_offset: REG0,
            target_offset: REG3,
            target_mask: TARGET_FIELDS,
            ok_at: 0,
            time: Timebase::default(),
        }
    }

    /// RT1176 startup registers at 0x40ca8000. Reset values from NXP
    /// mcux-soc-svd a7d2076d, MIMXRT1176_cm7.xml. Active buck targets only.
    pub fn rt1176() -> Self {
        Self {
            regs: [
                3,
                0x0f0b_100c,
                0x0403_0511,
                0x01cd_5430,
                0x0210_8089,
                0x0098_0000,
            ],
            status_offset: 8,
            target_offset: 4,
            target_mask: 0x1f1f,
            ok_at: 0,
            time: Timebase::default(),
        }
    }

    pub fn read_reg(&self, off: u32) -> u32 {
        let i = (off / 4) as usize;
        if i >= self.status_offset as usize / 4 + 4 {
            return 0;
        }
        let v = self.regs[i];
        if off & !3 == self.status_offset {
            let ok = self.time.now() >= self.ok_at;
            (v & !STS_DC_OK) | if ok { STS_DC_OK } else { 0 }
        } else {
            v
        }
    }

    pub fn write_reg(&mut self, off: u32, value: u32, mask: u32) {
        let i = (off / 4) as usize;
        if i >= self.status_offset as usize / 4 + 4 {
            return;
        }
        let old = self.regs[i];
        let mask = if off & !3 == self.status_offset {
            mask & !STS_DC_OK
        } else {
            mask
        };
        let new = (old & !mask) | (value & mask);
        self.regs[i] = new;
        if off & !3 == self.target_offset && (old ^ new) & self.target_mask != 0 {
            self.ok_at = self.time.now() + self.time.us(SETTLE_US);
        }
    }
}

impl Peripheral for ImxrtDcdc {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(byte_of(self.read_reg(offset as u32 & !3), offset))
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let shift = (offset & 3) * 8;
        self.write_reg(offset as u32 & !3, (value as u32) << shift, 0xFF << shift);
        Ok(())
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_reg(offset as u32))
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.write_reg(offset as u32, value, u32::MAX);
        Ok(())
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn attach_cycle_clock(&mut self, clock: crate::CycleClock) {
        self.time.attach_clock(clock);
    }
    fn attach_cpu_hz(&mut self, hz: u64) {
        self.time.attach_cpu_hz(hz);
    }
    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CycleClock;

    #[test]
    fn target_change_drops_dc_ok_until_settled() {
        let mut d = ImxrtDcdc::new();
        let c = CycleClock::default();
        d.attach_cycle_clock(c.clone());
        assert_ne!(d.read_reg(REG0) & STS_DC_OK, 0);
        // SDK: REG3 = (REG3 & ~TRG_MASK) | TRG(0x12) for 1.275 V.
        d.write_reg(REG3, (0x10E & !0x1F) | 0x12, u32::MAX);
        assert_eq!(d.read_reg(REG0) & STS_DC_OK, 0);
        c.publish(d.time.us(SETTLE_US));
        assert_ne!(d.read_reg(REG0) & STS_DC_OK, 0);
    }

    #[test]
    fn rt1176_active_buck_target_controls_status() {
        let mut d = ImxrtDcdc::rt1176();
        let c = CycleClock::default();
        d.attach_cycle_clock(c.clone());
        assert_eq!(d.read_reg(4), 0x0f0b_100c);
        d.write_reg(8, 0, STS_DC_OK);
        d.write_reg(0x14, 0, u32::MAX);
        assert_ne!(d.read_reg(8) & STS_DC_OK, 0);
        d.write_reg(4, 0x1100, 0x1f00);
        assert_eq!(d.read_reg(8) & STS_DC_OK, 0);
        c.publish(d.time.us(SETTLE_US));
        assert_ne!(d.read_reg(8) & STS_DC_OK, 0);
    }
}
