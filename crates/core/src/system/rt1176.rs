// SPDX-License-Identifier: MIT

//! i.MX RT1176 M7-first boot using preloaded images. Register addresses
//! and masks from NXP MIMXRT1176_cm7.h, MIMXRT1176_cm4.h and fsl_soc_src.h. M4
//! release bit, vector fields, SRC scratch registers and M4 core reset
//! slice plus cache and watchdog startup controls are modeled. No ROM image copy, clock timing or domain resets.

mod io;
mod oscillator;
pub use io::connect_io;

use crate::{cpu::CortexM, peripherals::imxrt::mu::connect_rt1176, Machine, Peripheral, SimResult};
use std::sync::{
    atomic::{AtomicU32, Ordering::SeqCst},
    Arc,
};

#[derive(Default, Debug)]
struct State {
    vtor: AtomicU32,
    pmu: [AtomicU32; 5],
    wcr: [AtomicU32; 2],
    clock_routes: [AtomicU32; 13],
    usb_cache: AtomicU32,
    lmem: [AtomicU32; 2],
    release: AtomicU32,
    reset: AtomicU32,
    scratch: [AtomicU32; 20],
}

#[derive(Debug)]
struct Window(Arc<State>, u64);

const GPR: u64 = 0x40c0_c000;
const SRC: u64 = 0x40c0_4000;

const GPR28: u64 = 0x400e_4070;
const PCCCR: u64 = 0xe008_2000;
const PSCCR: u64 = 0xe008_2800;

/// Install the RT1170 M7 L1 maintenance window before configure_cortex_m
/// collects geometry for the SCB. See IMXRT1170CEC section 1.
pub fn install_cm7_cache(bus: &mut crate::bus::SystemBus) {
    use crate::peripherals::cortex_m7_cache::{CortexM7Cache, L1CacheGeometry};
    let geometry = L1CacheGeometry::new(32, 32).expect("RT1176 L1 sizes");
    bus.replace_or_add_peripheral_at(
        "cm7_cache",
        0xe000_ef50,
        0x30,
        None,
        Box::new(CortexM7Cache::new(geometry)),
    );
}

const BIAS_CTRL2: u64 = 0x40c8_4560;
const WB_EN: u32 = 1 << 24;
const WB_OK: u32 = 1 << 26;

impl Window {
    fn field(&self, offset: u64) -> (&AtomicU32, u32, u32) {
        let s = &self.0;
        match self.1 + (offset & !3) {
            0x4003_0000 => (&s.wcr[0], 0xffff, 0),
            0x4003_4000 => (&s.wcr[1], 0xffff, 0),
            0x40c8_4510 => (&s.pmu[0], u32::MAX, 0),
            0x40c8_4520 => (&s.pmu[1], u32::MAX, 0),
            0x40c8_4530 => (&s.pmu[2], u32::MAX, 0),
            0x40c8_4550 => (&s.pmu[3], u32::MAX, 0),
            BIAS_CTRL2 => (&s.pmu[4], !(WB_OK | (1 << 25)), 0),
            // MIMXRT1176 IOMUXC_GPR0..6 and 22..27. Share the mux
            // selections only. No domain write protection or signal timing.
            0x400e_4000..=0x400e_4018 => {
                let i = (offset / 4) as usize;
                let mask = [0x1ff, 0x103, 0x303, 0x7ff, 0xf, 0x1f, 0xff][i];
                (&s.clock_routes[i], mask, 0)
            }
            0x400e_4058..=0x400e_406c => {
                let i = (offset / 4) as usize;
                (&s.clock_routes[7 + i], [1, 7, 3, 1, 1, 1][i], 0)
            }
            GPR28 => (&s.usb_cache, 1 << 13, 0),
            // Ideal coherent memory. LMEM invalidation completes immediately,
            // leaving ENWRBUF and ENCACHE while GO reads clear.
            PCCCR => (&s.lmem[0], 3, 0),
            PSCCR => (&s.lmem[1], 3, 0),
            GPR => (&s.vtor, 0xfff8, 0),
            0x40c0_c004 => (&s.vtor, 0xffff, 16),
            SRC => (&s.release, 1, 0),
            0x40c0_4284 => (&s.reset, 1, 0),
            0x40c0_4290 => (&s.reset, 0, 0), // synchronous reset, never busy
            0x40c0_4014..=0x40c0_4060 => (&s.scratch[(offset / 4) as usize], u32::MAX, 0),
            _ => (&s.reset, 0, 0),
        }
    }
}

impl Peripheral for Window {
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let (reg, mask, shift) = self.field(offset);
        let value = (reg.load(SeqCst) >> shift) & mask;
        // Ideal bias supply. No settling time or test output. The SDK
        // selects a well with WB_PWR_SW_EN_1P8 before polling WB_OK.
        if self.1 == BIAS_CTRL2 && value & WB_EN != 0 && value & 0x1c00 != 0 {
            return Ok(value | WB_OK);
        }
        Ok(value)
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let (reg, mask, shift) = self.field(offset);
        reg.fetch_update(SeqCst, SeqCst, |prev| {
            Some((prev & !(mask << shift)) | ((value & mask) << shift))
        })
        .unwrap();
        Ok(())
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.read_u32(offset & !3)?.to_le_bytes()[offset as usize & 3])
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let mut bytes = self.read_u32(offset & !3)?.to_le_bytes();
        bytes[offset as usize & 3] = value;
        self.write_u32(offset & !3, u32::from_le_bytes(bytes))
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

pub struct Rt1176Pair {
    pub cm7: Machine<CortexM>,
    pub cm4: Machine<CortexM>,
    state: Arc<State>,
    running: bool,
}

impl Rt1176Pair {
    pub fn new(mut cm7: Machine<CortexM>, mut cm4: Machine<CortexM>) -> Self {
        connect_rt1176(&mut cm7.bus, &mut cm4.bus);
        oscillator::attach(&mut cm7.bus, &mut cm4.bus);
        let roots = Arc::new(std::array::from_fn(|_| AtomicU32::new(0)));
        for bus in [&mut cm7.bus, &mut cm4.bus] {
            bus.replace_or_add_peripheral_at(
                "ccm_roots",
                0x40cc_0000,
                79 * 0x80,
                None,
                Box::new(ClockRoots(roots.clone())),
            );
        }
        let state = Arc::new(State {
            // LPSR analog, digital 2, digital and bias controls. Reset values
            // from NXP MIMXRT1176_cm7.xml, mcux-soc-svd a7d2076d.
            pmu: [0x108, 2, 0x0130_1c05, 0, 0].map(AtomicU32::new),
            clock_routes: std::array::from_fn(|i| AtomicU32::new(if i == 0 { 0x18 } else { 0 })),
            wcr: [AtomicU32::new(0x30), AtomicU32::new(0x30)],
            ..State::default()
        });
        for (name, addr) in [("rtwdog3", 0x4003_8000), ("rtwdog4", 0x40c1_0000)] {
            let regs = Arc::new(std::sync::Mutex::new(RtConfig {
                cs: 0x2180,
                timeout: 0x7d00,
            }));
            for bus in [&mut cm7.bus, &mut cm4.bus] {
                bus.replace_or_add_peripheral_at(
                    name,
                    addr,
                    12,
                    None,
                    Box::new(RtWatchdog(regs.clone())),
                );
            }
        }
        for (name, addr) in [("lmem_pc", PCCCR), ("lmem_ps", PSCCR)] {
            cm4.bus.replace_or_add_peripheral_at(
                name,
                addr,
                4,
                None,
                Box::new(Window(state.clone(), addr)),
            );
        }
        for bus in [&mut cm7.bus, &mut cm4.bus] {
            for (name, addr, size) in [
                ("lpsr_ana", 0x40c8_4510, 4),
                ("lpsr_dig2", 0x40c8_4520, 4),
                ("lpsr_dig", 0x40c8_4530, 4),
                ("bias_ctrl", 0x40c8_4550, 4),
                ("bias_ctrl2", BIAS_CTRL2, 4),
                ("wdog1_wcr", 0x4003_0000, 2),
                ("wdog2_wcr", 0x4003_4000, 2),
                ("iomuxc_gpr0_6", 0x400e_4000, 28),
                ("iomuxc_gpr22_27", 0x400e_4058, 24),
                ("iomuxc_gpr28", GPR28, 4),
                ("cm4_vtor", GPR, 8),
                ("src_scr", SRC, 4),
                ("src_gpr", SRC + 0x14, 80),
                ("src_m4_ctrl", SRC + 0x284, 4),
                ("src_m4_stat", SRC + 0x290, 4),
            ] {
                bus.replace_or_add_peripheral_at(
                    name,
                    addr,
                    size,
                    None,
                    Box::new(Window(state.clone(), addr)),
                );
            }
        }
        Self {
            cm7,
            cm4,
            state,
            running: false,
        }
    }

    /// Interleave one instruction per released CPU. Resets vector the M4
    /// through its local address space without disturbing M7 or the MU.
    pub fn step(&mut self) -> SimResult<bool> {
        self.cm7.step()?;
        let released = self.state.release.load(SeqCst) != 0;
        if released {
            if !self.running || self.state.reset.load(SeqCst) != 0 {
                self.state.reset.store(0, SeqCst);
                self.cm4.cpu.set_vtor(self.state.vtor.load(SeqCst));
                self.cm4.reset()?;
            }
            self.cm4.step()?;
        }
        self.running = released;
        Ok(released)
    }
}

/// Share the optional MCUXpresso __use_shmem__ RPMsg data window.
/// Call before loading firmware. This models coherent data access only.
pub fn connect_rpmsg_ram(
    cm7: &mut crate::bus::SystemBus,
    cm4: &mut crate::bus::SystemBus,
) -> anyhow::Result<()> {
    super::shared_ram::connect(cm7, cm4, "rpmsg_ram", 0x202c_0000, 0x2000)
}

// RT1176 SystemInit uses the 32-bit command mode. Reset values from
// NXP mcux-soc-svd a7d2076d, MIMXRT1176_cm7.xml. Configuration only:
// no countdown, refresh, reconfiguration time limit or reset generation.
#[derive(Debug)]
struct RtConfig {
    cs: u32,
    timeout: u32,
}

#[derive(Debug)]
struct RtWatchdog(Arc<std::sync::Mutex<RtConfig>>);

impl Peripheral for RtWatchdog {
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let r = self.0.lock().unwrap();
        Ok(match offset {
            0 => r.cs,
            8 => r.timeout,
            _ => 0,
        })
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        const UPDATE: u32 = 1 << 5;
        const RCS: u32 = 1 << 10;
        const ULK: u32 = 1 << 11;
        const CMD32EN: u32 = 1 << 13;
        let mut r = self.0.lock().unwrap();
        match offset {
            4 if value == 0xd928_c520
                && r.cs & CMD32EN != 0
                && (r.cs & RCS == 0 || r.cs & UPDATE != 0) =>
            {
                r.cs = (r.cs & !RCS) | ULK;
            }
            8 if r.cs & ULK != 0 => r.timeout = value,
            0 if r.cs & ULK != 0 => r.cs = (value & 0xb3ff) | RCS,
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
    fn write(&mut self, _: u64, _: u8) -> SimResult<()> {
        Ok(())
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

/// Supply the 144 OCOTP shadow words used by RT1176 firmware. The caller
/// chooses the simulated chip configuration. No programming or reload.
pub fn connect_ocotp(
    cm7: &mut crate::bus::SystemBus,
    cm4: &mut crate::bus::SystemBus,
    words: [u32; 144],
) {
    let words = Arc::new(words);
    for bus in [cm7, cm4] {
        bus.replace_or_add_peripheral_at(
            "ocotp_shadows",
            0x40ca_c800,
            144 * 16,
            None,
            Box::new(Shadows(words.clone())),
        );
    }
}

struct Shadows(Arc<[u32; 144]>);
impl std::fmt::Debug for Shadows {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("OCOTP shadows")
    }
}

impl Peripheral for Shadows {
    fn read(&self, offset: u64) -> SimResult<u8> {
        // MIMXRT1176_cm7.h OCOTP_Type::FUSEN has 12 reserved bytes per word.
        Ok(match self.0.get((offset / 16) as usize) {
            Some(word) if offset % 16 < 4 => word.to_le_bytes()[(offset & 3) as usize],
            _ => 0,
        })
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn write(&mut self, _: u64, _: u8) -> SimResult<()> {
        Ok(())
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

// MIMXRT1176_cm7.h CCM.CLOCK_ROOT. Only direct software control.
// STATUS0 reflects the selected root immediately. No rate or PLL timing.
#[derive(Debug)]
struct ClockRoots(Arc<[AtomicU32; 79]>);

impl Peripheral for ClockRoots {
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(match offset % 0x80 {
            0 | 4 | 8 | 12 | 0x20 => self.0[(offset / 0x80) as usize].load(SeqCst),
            _ => 0,
        })
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        const CONTROL: u32 = 0x0100_07ff;
        let root = &self.0[(offset / 0x80) as usize];
        let value = value & CONTROL;
        match offset % 0x80 {
            0 => root.store(value, SeqCst),
            4 => {
                root.fetch_or(value, SeqCst);
            }
            8 => {
                root.fetch_and(!value, SeqCst);
            }
            12 => {
                root.fetch_xor(value, SeqCst);
            }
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
        let shift = (offset & 3) * 8;
        let word = offset & !3;
        let keep = if word & 0x7f == 0 {
            self.read_u32(word)? & !(0xff << shift)
        } else {
            0
        };
        self.write_u32(word, keep | (u32::from(value) << shift))
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}
