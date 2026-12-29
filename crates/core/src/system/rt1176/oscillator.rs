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
    sys: [SystemPll; 2],
    fractional: [FractionalPll; 3],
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
        sys: [
            SystemPll::new(0x4000_0003, 0x8ca0_918d, 0x0020_0010),
            SystemPll::new(0x4000_0000, 0xa098_909b, 0x0080_0008),
        ],
        fractional: std::array::from_fn(|_| FractionalPll {
            ctrl: 0x4000,
            ai: Indirect::default(),
        }),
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
            ("sys_pll3", 0x210, 0x24),
            ("sys_pll2", 0x240, 0x34),
            ("sys_pll1", 0x2c0, 4),
            ("audio_pll", 0x300, 4),
            ("video_pll", 0x350, 4),
            ("pll_ai", 0x850, 0x84),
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
            addr @ 0x210..=0x233 => s.sys[0].read(addr - 0x210, s.supplied()),
            addr @ (0x240 | 0x250 | 0x270) => s.sys[1].read(addr - 0x240, s.supplied()),
            0x2c0 => s.fractional[0].status(s.supplied()),
            0x300 => s.fractional[1].status(s.supplied()),
            0x350 => s.fractional[2].status(s.supplied()),
            addr @ 0x850..=0x8d3 => {
                let ai = &s.fractional[((addr - 0x850) / 0x30) as usize].ai;
                match (addr - 0x850) % 0x30 {
                    0 => ai.ctrl,
                    16 => ai.write_data,
                    32 => ai.read_data,
                    _ => 0,
                }
            }
            0x200 => {
                // Lock only once the regulator and reference are enabled,
                // POWERUP is set and HOLD_RING_OFF has been released.
                let ready = s.supplied() && s.arm & 0x3000 == 0x2000;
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
            addr @ 0x210..=0x233 => {
                let supplied = s.supplied();
                s.sys[0].write(addr - 0x210, value, supplied);
            }
            addr @ (0x240 | 0x250 | 0x270) => {
                let supplied = s.supplied();
                s.sys[1].write(addr - 0x240, value, supplied);
            }
            0x2c0 => s.fractional[0].ctrl = value & 0x9e00_6000,
            0x300 => s.fractional[1].ctrl = value & 0x8000_6000,
            0x350 => s.fractional[2].ctrl = value & 0x8100_6000,
            addr @ 0x850..=0x8d3 => {
                let ai = &mut s.fractional[((addr - 0x850) / 0x30) as usize].ai;
                match (addr - 0x850) % 0x30 {
                    0 => ai.control(value),
                    16 => ai.write_data = value,
                    _ => {}
                }
            }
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

impl Osc {
    fn supplied(&self) -> bool {
        self.ldo.regs[0] & 1 != 0 && self.reference & 16 != 0
    }
}

const STABLE: u32 = 1 << 29;

#[derive(Debug)]
struct FractionalPll {
    ctrl: u32,
    ai: Indirect,
}
impl FractionalPll {
    fn status(&self, supplied: bool) -> u32 {
        // Regulator on, power up and startup hold released.
        let locked = supplied && self.ai.regs[0] & 0x0040_6000 == 0x0040_4000;
        self.ctrl | if locked { STABLE } else { 0 }
    }
}

#[derive(Debug)]
struct SystemPll {
    ctrl: u32,
    pfd: u32,
    update: u32,
    power_mask: u32,
}
impl SystemPll {
    fn new(ctrl: u32, pfd: u32, power_mask: u32) -> Self {
        Self {
            ctrl,
            pfd,
            update: 0,
            power_mask,
        }
    }
    fn locked(&self, supplied: bool) -> bool {
        supplied && self.ctrl & (self.power_mask | 0x800) == self.power_mask
    }
    fn read(&self, off: u64, supplied: bool) -> u32 {
        match off {
            0 => self.ctrl | if self.locked(supplied) { STABLE } else { 0 },
            0x10 => self.update,
            0x20 | 0x30 => self.pfd,
            _ => 0,
        }
    }
    fn write(&mut self, off: u64, value: u32, supplied: bool) {
        const PFD_STATUS: u32 = 0x4040_4040;
        match off {
            0 => self.ctrl = value & !STABLE,
            0x10 => {
                // Each updated fractional divider toggles its own stable bit.
                let changes = (self.update ^ value) & 0x1e;
                if self.locked(supplied) {
                    for i in 0..4 {
                        if changes & (2 << i) != 0 {
                            self.pfd ^= 0x40 << (8 * i);
                        }
                    }
                }
                self.update = value & 0x1e;
            }
            0x20 | 0x30 => self.pfd = (value & !PFD_STATUS) | (self.pfd & PFD_STATUS),
            _ => {}
        }
    }
}
