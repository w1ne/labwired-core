// SPDX-License-Identifier: MIT

//! RT1176 ANADIG oscillator controls. Offsets and reset values from NXP
//! MIMXRT1176_cm7.xml, indirect access per fsl_anatop_ai.h. Ideal clock
//! sources with immediate stabilization. No frequency or trim simulation.

use crate::{bus::SystemBus, Peripheral, SimResult};
use std::sync::{Arc, Mutex};

#[derive(Default, Debug)]
struct Indirect {
    ctrl: u32,
    write_data: u32,
    read_data: u32,
    regs: [u32; 8],
}

impl Indirect {
    fn control(&mut self, value: u32) {
        const TOGGLE: u32 = 1 << 8;
        const DONE: u32 = 1 << 9;
        const READ: u32 = 1 << 16;
        let edge = (self.ctrl ^ value) & TOGGLE != 0;
        self.ctrl = (self.ctrl & DONE) | (value & (READ | TOGGLE | 0xff));
        if !edge {
            return;
        }
        self.transfer(value);
        self.ctrl ^= DONE;
    }

    fn transfer(&mut self, value: u32) {
        const READ: u32 = 1 << 16;
        let address = (value & 0xff) as usize;
        if let Some(reg) = self.regs.get_mut(address >> 4) {
            if value & READ != 0 {
                self.read_data = *reg;
            } else {
                match address & 15 {
                    0 => *reg = self.write_data,
                    4 => *reg |= self.write_data,
                    8 => *reg &= !self.write_data,
                    12 => *reg ^= self.write_data,
                    _ => {}
                }
            }
        } else {
            self.read_data = 0;
        }
    }
}

#[derive(Debug)]
struct Osc {
    direct: [u32; 13],
    ai: Indirect,
    ldo: Indirect,
    ldo_control: u32,
    reference: u32,
    arm: u32,
}

#[derive(Debug)]
struct Window(Arc<Mutex<Osc>>, u64);

pub(super) fn attach(a: &mut SystemBus, b: &mut SystemBus) {
    let mut osc = Osc {
        direct: [0; 13],
        ai: Indirect::default(),
        ldo: Indirect::default(),
        ldo_control: 1,
        reference: 0,
        arm: 0x4000_00a6,
    };
    osc.direct[1] = 0x0179_01f2;
    osc.direct[2] = 0x80;
    osc.direct[5] = 1;
    osc.direct[12] = 7;
    let state = Arc::new(Mutex::new(osc));
    for bus in [a, b] {
        for (name, off, len) in [
            ("anadig_osc", 0x10, 0xb4),
            ("ai400m", 0x920, 0x24),
            ("arm_pll", 0x200, 4),
            ("pmu_ldo_pll", 0x500, 4),
            ("pmu_ref", 0x570, 4),
            ("soc_ai", 0x820, 0x24),
        ] {
            bus.replace_or_add_peripheral_at(
                name,
                0x40c8_4000 + off,
                len,
                None,
                Box::new(Window(state.clone(), off)),
            );
        }
    }
}

impl Peripheral for Window {
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let s = self.0.lock().unwrap();
        Ok(match self.1 + offset {
            0x200 => {
                // Lock only once the regulator and reference are enabled,
                // POWERUP is set and HOLD_RING_OFF has been released.
                let ready =
                    s.ldo.regs[0] & 1 != 0 && s.reference & 16 != 0 && s.arm & 0x3000 == 0x2000;
                s.arm | if ready { 1 << 29 } else { 0 }
            }
            0x500 => s.ldo_control,
            0x570 => s.reference,
            0x820 => s.ldo.ctrl,
            0x830 => s.ldo.write_data,
            0x840 => s.ldo.read_data,
            0x920 => s.ai.ctrl,
            0x930 => s.ai.write_data,
            0x940 => s.ai.read_data,
            addr @ (0x10 | 0x20 | 0x40 | 0x50 | 0x60 | 0xc0) => s.direct[addr as usize / 16],
            _ => 0,
        })
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let mut s = self.0.lock().unwrap();
        match self.1 + offset {
            0x200 => s.arm = value & 0xc003_f0ff,
            0x500 => {
                // The LDO uses a separate PMU toggle, unlike RC400M.
                if (s.ldo_control ^ value) & (1 << 16) != 0 {
                    let control = s.ldo.ctrl;
                    s.ldo.transfer(control);
                }
                s.ldo_control = value & !(1 << 30);
            }
            0x570 => s.reference = value,
            0x820 => s.ldo.ctrl = value & 0x100ff,
            0x830 => s.ldo.write_data = value,
            0x920 => s.ai.control(value),
            0x930 => s.ai.write_data = value,
            0x20 => {
                const ENABLE: u32 = 1 << 4;
                const STABLE: u32 = 1 << 30;
                s.direct[2] = (value & !STABLE) | if value & ENABLE != 0 { STABLE } else { 0 };
            }
            addr @ (0x10 | 0x40 | 0x50 | 0x60 | 0xc0) => s.direct[addr as usize / 16] = value,
            _ => {}
        }
        Ok(())
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.read_u32(offset & !3)?.to_le_bytes()[offset as usize & 3])
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let mut bytes = self.read_u32(offset & !3)?.to_le_bytes();
        bytes[offset as usize & 3] = value;
        self.write_u32(offset & !3, u32::from_le_bytes(bytes))
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}
