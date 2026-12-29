// SPDX-License-Identifier: MIT
//! STM32H743/753 Ethernet (RM0433), normal descriptors on DMA channel 0.
//! DMA never follows guest pointers into peripherals, flash or the core's TCM.
use crate::network::ethernet::EthernetPort;
use crate::{Bus, Peripheral, PeripheralTickResult, SimResult};

const MAC: usize = 0;
const MDIO: usize = 0x200 / 4;
const DATA: usize = 0x204 / 4;
const MODE: usize = 0x1000 / 4;
const CH: usize = 0x1100 / 4;
const TX: usize = 0x1104 / 4;
const RX: usize = 0x1108 / 4;
const TX_BASE: usize = 0x1114 / 4;
const RX_BASE: usize = 0x111c / 4;
const TX_TAIL: usize = 0x1120 / 4;
const TX_LEN: usize = 0x112c / 4;
const RX_LEN: usize = 0x1130 / 4;
const ENABLE: usize = 0x1134 / 4;
const TX_PTR: usize = 0x1144 / 4;
const RX_PTR: usize = 0x114c / 4;
const STATUS: usize = 0x1160 / 4;

const OWN: u32 = 1 << 31;
const FIRST: u32 = 1 << 29;
const LAST: u32 = 1 << 28;
const NIS: u32 = 1 << 15;
const AIS: u32 = 1 << 14;
const FBE: u32 = 1 << 12;
const RBU: u32 = 1 << 7;
const RI: u32 = 1 << 6;
const TBU: u32 = 1 << 2;
const TI: u32 = 1;

#[derive(Debug)]
pub struct Ethernet {
    regs: Box<[u32]>,
    phy: [u16; 32],
    port: Option<EthernetPort>,
    kicked: bool,
    partial: Vec<u8>,
}
impl Default for Ethernet {
    fn default() -> Self {
        let mut mac = Self {
            regs: vec![0; 0x1200 / 4].into_boxed_slice(),
            phy: [0; 32],
            port: None,
            kicked: false,
            partial: vec![],
        };
        mac.reset_phy();
        mac
    }
}

fn dma(addr: u32, len: usize) -> Result<u64, u32> {
    let a = u64::from(addr);
    let end = a + len as u64;
    if (a >= 0x2400_0000 && end <= 0x2408_0000)
        || (a >= 0x3000_0000 && end <= 0x3004_8000)
        || (a >= 0x3800_0000 && end <= 0x3801_0000)
    {
        Ok(a)
    } else {
        Err(FBE)
    }
}
impl Ethernet {
    fn reset_phy(&mut self) {
        self.phy = [0; 32];
        self.phy[0] = 0x1000;
        self.phy[2] = 0x0007;
        self.phy[3] = 0xc130;
        self.phy[4] = 0x01e1;
    }
    fn mdio(&mut self, v: u32) {
        let addr = (v >> 21) & 31;
        let reg = ((v >> 16) & 31) as usize;
        let link =
            self.phy[0] & 0x0c00 == 0 && self.port.as_ref().is_some_and(EthernetPort::link_up);
        match (v >> 2) & 3 {
            1 if addr == 0 => {
                let value = self.regs[DATA] as u16;
                if reg == 0 && value & 0x8000 != 0 {
                    self.reset_phy();
                } else if !matches!(reg, 1..=3 | 31) {
                    self.phy[reg] = if reg == 0 { value & !0x200 } else { value };
                }
            }
            3 => {
                self.regs[DATA] = match (addr, reg) {
                    (0, 1) => 0x7809 | if link { 0x24 } else { 0 },
                    (0, 31) if link => 0x1018,
                    (0, n) => self.phy[n] as u32,
                    _ => 0xffff,
                }
            }
            _ => {}
        }
        self.regs[MDIO] = v & !1;
    }
    fn irq(&self) -> bool {
        let active = self.regs[STATUS] & self.regs[ENABLE];
        (active & NIS != 0 && active & (TI | RI | TBU) != 0)
            || (active & AIS != 0 && active & (FBE | RBU) != 0)
    }
    fn write_word(&mut self, i: usize, v: u32) {
        if i >= self.regs.len() {
            return;
        }
        match i {
            MODE if v & 1 != 0 => {
                self.regs.fill(0);
                self.partial.clear();
                self.kicked = false;
            }
            STATUS => self.regs[i] &= !v,
            MDIO if v & 1 != 0 => self.mdio(v),
            TX_PTR | RX_PTR => {}
            0x340 => self.regs[i] = v & !1, // MTLTQOMR.FTQ
            _ => {
                self.regs[i] = v;
                match i {
                    TX_BASE => {
                        self.regs[TX_PTR] = v;
                        self.partial.clear();
                        self.kicked = false;
                    }
                    RX_BASE => self.regs[RX_PTR] = v,
                    TX_TAIL => self.kicked = true,
                    _ => {}
                }
            }
        }
    }
    fn descriptor(&self, tx: bool) -> Result<(u64, u32), u32> {
        let (base, len, ptr) = if tx {
            (TX_BASE, TX_LEN, TX_PTR)
        } else {
            (RX_BASE, RX_LEN, RX_PTR)
        };
        let bytes = 16 + 4 * ((self.regs[CH] >> 18) & 7);
        let first = self.regs[base];
        let last = first
            .checked_add(bytes * (self.regs[len] & 0x3ff))
            .ok_or(FBE)?;
        let p = self.regs[ptr];
        if p < first || p > last || p & 3 != 0 || !(p - first).is_multiple_of(bytes) {
            return Err(FBE);
        }
        Ok((dma(p, 16)?, if p == last { first } else { p + bytes }))
    }
    fn transmit(&mut self, bus: &mut dyn Bus) -> Result<(), u32> {
        // One doorbell can release a full ring. Limit the walk even for malformed tails.
        for _ in 0..=(self.regs[TX_LEN] & 0x3ff) {
            let (p, next) = self.descriptor(true)?;
            let cs = bus.read_u32(p + 12).map_err(|_| FBE)?;
            if cs & OWN == 0 {
                return if p as u32 == self.regs[TX_TAIL] {
                    Ok(())
                } else {
                    Err(TBU)
                };
            }
            if cs & (1 << 30) != 0 {
                return Err(FBE);
            } // context descriptors unsupported
            if cs & FIRST != 0 {
                self.partial.clear();
            } else if self.partial.is_empty() {
                return Err(FBE);
            }
            let sizes = bus.read_u32(p + 8).map_err(|_| FBE)?;
            for (off, n) in [(0, sizes & 0x3fff), (4, (sizes >> 16) & 0x3fff)] {
                if n == 0 {
                    continue;
                }
                if self.partial.len() + n as usize > 1522 {
                    return Err(FBE);
                }
                let src = dma(bus.read_u32(p + off).map_err(|_| FBE)?, n as usize)?;
                for j in 0..n {
                    self.partial
                        .push(bus.read_u8(src + u64::from(j)).map_err(|_| FBE)?);
                }
            }
            if cs & LAST != 0 && self.partial.len() < 14 {
                return Err(FBE);
            }
            bus.write_u32(p + 12, cs & (FIRST | LAST))
                .map_err(|_| FBE)?;
            self.regs[TX_PTR] = next;
            if cs & LAST != 0 {
                let frame = std::mem::take(&mut self.partial);
                if self.regs[MAC] & (1 << 12) != 0 {
                    self.receive(bus, &frame)?;
                } else if let Some(port) = &self.port {
                    port.send(frame);
                }
                if sizes & (1 << 31) != 0 {
                    self.regs[STATUS] |= TI | NIS;
                }
            }
            if next == self.regs[TX_TAIL] {
                break;
            }
        }
        Ok(())
    }
    fn receive(&mut self, bus: &mut dyn Bus, frame: &[u8]) -> Result<(), u32> {
        if self.regs[MAC] & 1 == 0 || self.regs[RX] & 1 == 0 {
            return Ok(());
        }
        let (p, next) = self.descriptor(false)?;
        let cs = bus.read_u32(p + 12).map_err(|_| FBE)?;
        if cs & OWN == 0 {
            return Err(RBU);
        }
        let size = (self.regs[RX] >> 1) & 0x3fff;
        if cs & (1 << 24) == 0 || frame.len() > size as usize {
            return Err(RBU);
        }
        let dst = dma(bus.read_u32(p).map_err(|_| FBE)?, frame.len())?;
        for (j, &byte) in frame.iter().enumerate() {
            bus.write_u8(dst + j as u64, byte).map_err(|_| FBE)?;
        }
        bus.write_u32(p + 12, FIRST | LAST | frame.len() as u32)
            .map_err(|_| FBE)?;
        self.regs[RX_PTR] = next;
        if cs & (1 << 30) != 0 {
            self.regs[STATUS] |= RI | NIS;
        }
        Ok(())
    }
}

impl Peripheral for Ethernet {
    fn attach_ethernet(&mut self, port: EthernetPort) -> bool {
        if self.port.is_some() {
            return false;
        }
        self.port = Some(port);
        true
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        if offset == 0x1008 {
            return Ok(u32::from(self.irq()));
        }
        Ok(self
            .regs
            .get((offset / 4) as usize)
            .copied()
            .unwrap_or_default())
    }
    fn read(&self, o: u64) -> SimResult<u8> {
        Ok((self.read_u32(o & !3)? >> (8 * (o % 4))) as u8)
    }
    fn write_u32(&mut self, o: u64, v: u32) -> SimResult<()> {
        self.write_word((o / 4) as usize, v);
        Ok(())
    }
    fn write(&mut self, o: u64, v: u8) -> SimResult<()> {
        let i = (o / 4) as usize;
        let old = if i == STATUS {
            0
        } else {
            self.read_u32(o & !3)?
        };
        let shift = 8 * (o % 4);
        self.write_word(i, (old & !(255 << shift)) | ((v as u32) << shift));
        Ok(())
    }
    fn needs_bus_tick(&self) -> bool {
        (self.kicked && self.regs[TX] & 1 != 0 && self.regs[MAC] & 2 != 0)
            || (self.port.is_some() && self.regs[RX] & 1 != 0 && self.regs[MAC] & 1 != 0)
    }
    fn tick_with_bus(&mut self, bus: &mut dyn Bus) {
        if self.kicked && self.regs[TX] & 1 != 0 && self.regs[MAC] & 2 != 0 {
            self.kicked = false;
            if let Err(e) = self.transmit(bus) {
                self.regs[STATUS] |= e | if e == TBU { NIS } else { AIS };
                if e == FBE {
                    self.partial.clear();
                    self.regs[TX] &= !1;
                }
            }
        }
        if let Some(frame) = self.port.as_ref().and_then(EthernetPort::receive) {
            if let Err(e) = self.receive(bus, &frame) {
                self.regs[STATUS] |= e | AIS;
                if e == FBE {
                    self.regs[RX] &= !1;
                }
            }
        }
    }
    fn tick(&mut self) -> PeripheralTickResult {
        PeripheralTickResult::with_irq(self.irq())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loopback_dma_ownership_irqs_and_invalid_addresses() {
        let mut bus = crate::bus::SystemBus::new();
        const BASE: u32 = 0x3000_0000;
        bus.ram = crate::memory::LinearMemory::new(4096, BASE as u64);
        let mut mac = Ethernet::default();
        for (reg, v) in [
            (MAC, 0x1003),
            (TX_BASE, BASE),
            (RX_BASE, BASE + 32),
            (ENABLE, NIS | TI | RI | AIS | RBU | FBE),
            (TX, 1),
            (RX, 129),
        ] {
            mac.write_word(reg, v);
        }
        let send = |mac: &mut Ethernet, bus: &mut crate::bus::SystemBus, src: u32| {
            for (off, v) in [(0, src), (8, 0x80000040), (12, OWN | FIRST | LAST | 64)] {
                bus.write_u32(BASE as u64 + off, v).unwrap();
            }
            mac.write_word(TX_TAIL, BASE);
            mac.tick_with_bus(bus);
        };
        let b = BASE as u64;
        bus.write_u32(b + 32, BASE + 256).unwrap();
        bus.write_u32(b + 44, OWN | 1 << 30 | 1 << 24).unwrap();
        bus.write_u32(b + 128, 0x44332211).unwrap();
        send(&mut mac, &mut bus, BASE + 128);
        assert_eq!(bus.read_u32(b + 256).unwrap(), 0x44332211);
        assert_eq!(bus.read_u32(b + 44).unwrap(), FIRST | LAST | 64);
        assert_eq!(bus.read_u32(b + 12).unwrap() & OWN, 0);
        assert!(mac.tick().irq);
        mac.write_word(STATUS, TI);
        assert!(mac.tick().irq);
        mac.write_word(STATUS, RI | NIS);
        assert!(!mac.tick().irq);
        send(&mut mac, &mut bus, BASE + 128);
        assert_eq!(mac.regs[STATUS] & (RBU | AIS), RBU | AIS);
        mac.write_word(STATUS, u32::MAX);
        send(&mut mac, &mut bus, 0x40028000);
        assert_eq!(mac.regs[STATUS], FBE | AIS);
        assert_ne!(bus.read_u32(b + 12).unwrap() & OWN, 0);
        assert!(mac.tick().irq);
    }
}
