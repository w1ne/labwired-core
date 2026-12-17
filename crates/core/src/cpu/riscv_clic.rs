// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! RISC-V Core-Local Interrupt Controller (CLIC), per hart.
//!
//! Opt-in per core: a hart without an attached [`Clic`] keeps its existing
//! mtvec/mip/mie behavior. With one attached and `mtvec[1:0] = 0b11` (CLIC
//! mode, `MTVEC_MODE_CSR` in IDF `riscv/csr_clic.h`) the hart:
//!
//! * arbitrates the pending-and-enabled interrupts by level, then by ID
//!   (larger ID wins a tie), and takes the winner only while `mstatus.MIE` is
//!   set and its level is above `max(mintstatus.mil, mintthresh)`;
//! * vectors a `shv` interrupt through the `mtvt` table (handler address =
//!   word at `mtvt + 4 * id`) and every other trap to `mtvec & !0x3F`;
//! * nests in hardware: entry saves `mil` in `mcause.mpil` (bits 23:16) and
//!   raises `mil` to the taken level; `mret` restores `mil` from `mpil`.
//!   `mcause.mpie` (bit 27) and `mcause.mpp` (bits 29:28) are aliases of
//!   `mstatus.MPIE` / `mstatus.MPP`.
//!
//! The memory-mapped layout is Espressif's `soc/clic_reg.h` (ESP32-S31, IDF
//! v6.2), given by [`ClicParams`]:
//!
//! | Offset                  | Register                | Model                      |
//! |-------------------------|-------------------------|----------------------------|
//! | `0x0`                   | `CLIC_INT_CONFIG_REG`   | NVBITS RO 1, MNLBITS R/W, NMBITS RO 0 |
//! | `0x4`                   | `CLIC_INT_INFO_REG`     | RO: NUM_INT, VERSION 0, CTLBITS |
//! | `0x8`                   | `CLIC_INT_THRESH_REG`   | bits 31:24 alias `mintthresh` |
//! | `ctrl + 4*i + 0`        | `BYTE_CLIC_INT_IP_REG`  | bit 0; written only for edge-triggered IDs |
//! | `ctrl + 4*i + 1`        | `BYTE_CLIC_INT_IE_REG`  | bit 0 |
//! | `ctrl + 4*i + 2`        | `BYTE_CLIC_INT_ATTR_REG`| SHV bit 0, TRIG bits 2:1, MODE bits 7:6 RO `0b11` |
//! | `ctrl + 4*i + 3`        | `BYTE_CLIC_INT_CTL_REG` | top `ctl_bits` R/W, the rest read 1 |
//!
//! Every other offset in the window is left to the bus, which does not map it,
//! so the access faults. That includes the other hart's window at
//! `DR_REG_CLIC_BASE + DUALCORE_CLIC_CTRL_OFF` (`soc/interrupt_reg.h`), which
//! is not modeled.
//!
//! Level arbitration uses the IDF's fixed `NLBITS = 3` (`clic_reg.h`), the
//! value `interrupt_clic_ll_get_priority` and `CLIC_INT_THRESH()` assume.
//! `CLIC_INT_INFO.CTLBITS` resets to 3 too, so every implemented `CTL` bit is
//! a level bit and there are no priority bits. The ROM helpers agree:
//! `esprv_intc_int_set_priority` writes `level << 5` to the `CTL` byte and
//! `esprv_intc_int_set_threshold` writes `(level << 5) | 0x1F` to
//! `mintthresh` (`esp32s31_rev0_rom.elf`). `MNLBITS` is stored and read back
//! but does not reshape levels: the ROM's `normal_boot` ORs `0x3` into
//! `CLIC_INT_CONFIG`, which by the header's field layout would be
//! `MNLBITS = 1` and contradict `NLBITS = 3`, so the field is not trusted.

/// Geometry of a CLIC instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClicParams {
    /// `DR_REG_CLIC_BASE`: `CLIC_INT_CONFIG_REG`, `_INFO_REG`, `_THRESH_REG`.
    pub base: u32,
    /// `DR_REG_CLIC_CTRL_BASE - DR_REG_CLIC_BASE`: start of the per-interrupt
    /// `CLIC_INT_CTRL_REG(i)` words.
    pub ctrl_offset: u32,
    /// `CLIC_INT_INFO.NUM_INT`; at most 64.
    pub num_irqs: u8,
    /// `CLIC_INT_INFO.CTLBITS`: implemented high bits of each `CTL` byte.
    pub ctl_bits: u8,
    /// CLIC ID of interrupt-matrix CPU line 0 (`CLIC_EXT_INTR_NUM_OFFSET`).
    pub ext_offset: u8,
}

impl ClicParams {
    /// ESP32-S31 HP core (`soc/clic_reg.h`: `DR_REG_CLIC_BASE` 0x1080_0000,
    /// `DR_REG_CLIC_CTRL_BASE` 0x1080_1000, `NUM_INT` 48, `CTLBITS` 3,
    /// `CLIC_EXT_INTR_NUM_OFFSET` 16).
    pub const ESP32S31: Self = Self {
        base: 0x1080_0000,
        ctrl_offset: 0x1000,
        num_irqs: 48,
        ctl_bits: 3,
        ext_offset: 16,
    };
}

const REG_CONFIG: u32 = 0x0;
const REG_INFO: u32 = 0x4;
const REG_THRESH: u32 = 0x8;
/// `CLIC_INT_CONFIG.NVBITS`: hardware vectoring is implemented.
const CONFIG_NVBITS: u32 = 1;
/// `BYTE_CLIC_INT_ATTR.MODE` is fixed to machine mode.
const ATTR_MODE_M: u8 = 0b11 << 6;
const ATTR_SHV: u8 = 1;
/// `BYTE_CLIC_INT_ATTR.TRIG` bit 0: 1 = edge, 0 = level.
const ATTR_TRIG_EDGE: u8 = 1 << 1;
/// `BYTE_CLIC_INT_ATTR.TRIG` bit 1 (with bit 0 set): falling edge.
const ATTR_TRIG_FALLING: u8 = 1 << 2;
const ATTR_WRITABLE: u8 = ATTR_SHV | ATTR_TRIG_EDGE | ATTR_TRIG_FALLING;

/// An interrupt the CLIC selected for the hart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClicPick {
    pub id: u32,
    /// The 8-bit interrupt level (`CTL` with unimplemented bits read as 1).
    pub level: u8,
    pub shv: bool,
}

/// One hart's CLIC: per-interrupt IP/IE/ATTR/CTL, the threshold, the current
/// level and the vector table base.
#[derive(Debug, Clone)]
pub struct Clic {
    params: ClicParams,
    ip: u64,
    ie: u64,
    attr: [u8; 64],
    ctl: [u8; 64],
    mnlbits: u8,
    /// IDs configured edge-triggered (`TRIG` bit 0), and of those the
    /// falling-edge ones (`TRIG` = 0b11). Derived from `attr`.
    edge: u64,
    falling: u64,
    /// Interrupt-matrix lines at the last [`Self::sample`], in CLIC-ID space.
    lines: u64,
    /// `mintthresh` (CSR 0x347), also `CLIC_INT_THRESH_REG[31:24]`.
    pub mintthresh: u8,
    /// `mintstatus.mil` (CSR 0xFB1 bits 31:24): level of the running handler.
    pub mil: u8,
    /// `mtvt` (CSR 0x307): base of the hardware vector table.
    pub mtvt: u32,
}

impl Clic {
    pub fn new(params: ClicParams) -> Self {
        assert!(params.num_irqs <= 64, "CLIC model holds at most 64 IDs");
        assert!(params.ctl_bits <= 8);
        Self {
            params,
            ip: 0,
            ie: 0,
            attr: [0; 64],
            ctl: [0; 64],
            mnlbits: 0,
            edge: 0,
            falling: 0,
            lines: 0,
            mintthresh: 0,
            mil: 0,
            mtvt: 0,
        }
    }

    pub fn params(&self) -> ClicParams {
        self.params
    }

    fn id_mask(&self) -> u64 {
        if self.params.num_irqs == 64 {
            u64::MAX
        } else {
            (1u64 << self.params.num_irqs) - 1
        }
    }

    /// `CTL` bits that are not implemented and read as 1.
    fn ctl_ones(&self) -> u8 {
        (0xFFu32 >> self.params.ctl_bits) as u8
    }

    fn is_edge(&self, id: usize) -> bool {
        self.edge & (1 << id) != 0
    }

    /// Offset of `addr` in this CLIC's register window, or `None` when the
    /// address is not one of its registers.
    pub fn offset(&self, addr: u32) -> Option<u32> {
        let off = addr.wrapping_sub(self.params.base);
        let ctrl_end = self.params.ctrl_offset + 4 * u32::from(self.params.num_irqs);
        (off < REG_THRESH + 4 || (self.params.ctrl_offset..ctrl_end).contains(&off)).then_some(off)
    }

    fn read_byte(&self, off: u32) -> u8 {
        let word = |w: u32| (w >> ((off & 3) * 8)) as u8;
        match off & !3 {
            REG_CONFIG => word(CONFIG_NVBITS | u32::from(self.mnlbits) << 1),
            REG_INFO => {
                word(u32::from(self.params.num_irqs) | u32::from(self.params.ctl_bits) << 21)
            }
            REG_THRESH => word(u32::from(self.mintthresh) << 24),
            _ => {
                let id = ((off - self.params.ctrl_offset) / 4) as usize;
                match off & 3 {
                    0 => (self.ip >> id) as u8 & 1,
                    1 => (self.ie >> id) as u8 & 1,
                    2 => self.attr[id] | ATTR_MODE_M,
                    _ => self.ctl[id] | self.ctl_ones(),
                }
            }
        }
    }

    fn write_byte(&mut self, off: u32, value: u8) {
        match off & !3 {
            REG_CONFIG if off & 3 == 0 => self.mnlbits = (value >> 1) & 0xF,
            REG_CONFIG | REG_INFO => {}
            REG_THRESH => {
                if off & 3 == 3 {
                    self.mintthresh = value;
                }
            }
            _ => {
                let id = ((off - self.params.ctrl_offset) / 4) as usize;
                let bit = 1u64 << id;
                match off & 3 {
                    // A level-triggered IP follows its line; only an edge
                    // latch is software-settable and -clearable.
                    0 if self.is_edge(id) => {
                        if value & 1 != 0 {
                            self.ip |= bit;
                        } else {
                            self.ip &= !bit;
                        }
                    }
                    0 => {}
                    1 => {
                        if value & 1 != 0 {
                            self.ie |= bit;
                        } else {
                            self.ie &= !bit;
                        }
                    }
                    2 => {
                        self.attr[id] = value & ATTR_WRITABLE;
                        self.edge &= !bit;
                        self.falling &= !bit;
                        if value & ATTR_TRIG_EDGE != 0 {
                            self.edge |= bit;
                            if value & ATTR_TRIG_FALLING != 0 {
                                self.falling |= bit;
                            }
                        }
                        if !self.is_edge(id) {
                            self.ip = (self.ip & !bit) | (self.lines & bit);
                        }
                    }
                    _ => self.ctl[id] = value & !self.ctl_ones(),
                }
            }
        }
    }

    /// Read `size` bytes at window offset `off` (little-endian).
    pub fn read(&self, off: u32, size: u32) -> u32 {
        (0..size).fold(0, |acc, i| {
            acc | u32::from(self.read_byte(off + i)) << (8 * i)
        })
    }

    /// Write `size` bytes at window offset `off` (little-endian).
    pub fn write(&mut self, off: u32, size: u32, value: u32) {
        for i in 0..size {
            self.write_byte(off + i, (value >> (8 * i)) as u8);
        }
    }

    /// Feed the interrupt-matrix CPU lines (bit `n` = CLIC ID
    /// `n + ext_offset`). A level-triggered ID's IP follows its line; an
    /// edge-triggered ID latches IP on the configured edge.
    pub fn sample(&mut self, ext_lines: u32) {
        let lines = (u64::from(ext_lines) << self.params.ext_offset) & self.id_mask();
        let rose = lines & !self.lines & self.edge & !self.falling;
        let fell = !lines & self.lines & self.falling;
        self.ip = (self.ip & self.edge) | rose | fell | (lines & !self.edge);
        self.lines = lines;
    }

    /// The 8-bit level of `id`.
    pub fn level(&self, id: u32) -> u8 {
        self.ctl[id as usize] | self.ctl_ones()
    }

    /// The pending-and-enabled interrupt with the highest level (the larger
    /// ID on a tie), ignoring the threshold and the current level.
    pub fn highest(&self) -> Option<ClicPick> {
        let mut ready = self.ip & self.ie & self.id_mask();
        let mut best: Option<ClicPick> = None;
        while ready != 0 {
            let id = 63 - ready.leading_zeros();
            ready &= !(1u64 << id);
            let level = self.level(id);
            if best.is_none_or(|b| level > b.level) {
                best = Some(ClicPick {
                    id,
                    level,
                    shv: self.attr[id as usize] & ATTR_SHV != 0,
                });
            }
        }
        best
    }

    /// The interrupt the hart takes now, given `mstatus.MIE`: the highest
    /// candidate whose level is above both `mil` and `mintthresh`.
    pub fn ready(&self, mie: bool) -> Option<ClicPick> {
        if !mie {
            return None;
        }
        self.highest()
            .filter(|p| p.level > self.mil.max(self.mintthresh))
    }

    /// Commit taking `pick`: raise `mil` and, for a hardware-vectored edge
    /// interrupt, clear its IP (the vector fetch is the acknowledge). Return
    /// the level the trap must save in `mcause.mpil`.
    pub fn take(&mut self, pick: ClicPick) -> u8 {
        let mpil = self.mil;
        self.mil = pick.level;
        if pick.shv && self.is_edge(pick.id as usize) {
            self.ip &= !(1u64 << pick.id);
        }
        mpil
    }
}
