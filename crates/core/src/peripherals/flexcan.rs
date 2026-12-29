// SPDX-License-Identifier: MIT
//! S32K3 FlexCAN mailbox mode. One 512-byte region holds 32 classic
//! mailboxes or 21/12/7 larger mailboxes. Unused tail words do not carry
//! over. IDs occupy bits 28:18 (standard) or 28:0 (extended).
use crate::bus::bus_trace::BusTrace;
use crate::network::{CanFrame, CanRxRejection};
use crate::{Peripheral, PeripheralTickResult, SimResult};
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc::{Receiver, Sender},
};

const MDIS: u32 = 1 << 31;
const FRZ: u32 = 1 << 30;
const HALT: u32 = 1 << 28;
const NOTRDY: u32 = 1 << 27;
const RESET: u32 = 1 << 25;
const FRZACK: u32 = 1 << 24;
const LPMACK: u32 = 1 << 20;
const FDEN: u32 = 1 << 11;
const IDE: u32 = 1 << 21;
const RTR: u32 = 1 << 20;
const EDL: u32 = 1 << 31;
const BRS: u32 = 1 << 30;
const CODE: u32 = 15 << 24;
const NONE: usize = usize::MAX;
const MASK: [usize; 3] = [0x28 / 4, 0x24 / 4, 0x6c / 4];
const FLAG: [usize; 3] = [0x30 / 4, 0x2c / 4, 0x74 / 4];
const ESR: usize = 0x20 / 4;
const MB: usize = 0x80 / 4;
const FDCTRL: usize = 0xc00 / 4;

#[derive(Debug)]
pub struct FlexCan {
    regs: Box<[u32]>,
    groups: usize,
    interrupts: [Option<u32>; 3],
    locked: AtomicUsize,
    // A TIMER read unlocks the selected RX mailbox via an immutable MMIO read.
    released: [std::sync::atomic::AtomicU32; 3],
    clock: Option<crate::CycleClock>,
    wire: Option<(Sender<CanFrame>, Receiver<CanFrame>)>,
    pub(crate) tx_frames: VecDeque<CanFrame>,
    trace: BusTrace,
    name: String,
    off: bool,
}
impl FlexCan {
    pub fn new(groups: usize, interrupts: [Option<u32>; 3]) -> Self {
        let mut dev = Self {
            regs: vec![0; 0xd00 / 4].into_boxed_slice(),
            groups: groups.clamp(1, 3),
            interrupts,
            locked: AtomicUsize::new(NONE),
            released: Default::default(),
            clock: None,
            wire: None,
            tx_frames: VecDeque::new(),
            trace: BusTrace::new(),
            name: String::new(),
            off: false,
        };
        dev.reset();
        dev
    }
    fn reset(&mut self) {
        self.regs.fill(0);
        self.regs[0] = 0xd890_000f;
        self.regs[4..=6].fill(u32::MAX);
        self.regs[0x880 / 4..0x880 / 4 + 32 * self.groups].fill(u32::MAX);
        self.regs[FDCTRL] = 0x8000_0100;
        self.regs[0x34 / 4] = if self.groups == 3 { 0x600000 } else { 0x800000 };
        self.off = false;
        self.locked.store(NONE, Ordering::Relaxed);
        for r in &self.released {
            r.store(0, Ordering::Relaxed);
        }
    }
    fn running(&self) -> bool {
        self.regs[0] & (MDIS | NOTRDY) == 0 && !self.off
    }
    fn stamp(&self) -> u32 {
        self.clock.as_ref().map_or(0, |c| c.now() as u32) & 65535
    }
    fn stride(&self, group: usize) -> usize {
        let size = if self.regs[0] & FDEN != 0 {
            (self.regs[FDCTRL] >> (16 + 3 * group)) & 3
        } else {
            0
        };
        2 + (2usize << size)
    }
    fn slots(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        (0..self.groups)
            .flat_map(|group| {
                let stride = self.stride(group);
                (0..128 / stride).map(move |slot| (MB + group * 128 + slot * stride, stride))
            })
            .take((self.regs[0] & 0x7f) as usize + 1)
            .enumerate()
            .map(|(n, (i, w))| (n, i, w))
    }
    fn mailbox(&self, word: usize) -> Option<(usize, usize)> {
        if !(MB..MB + self.groups * 128).contains(&word) {
            return None;
        }
        let group = (word - MB) / 128;
        let offset = (word - MB) % 128;
        let size = self.stride(group);
        if !offset.is_multiple_of(size) || offset + size > 128 {
            return None;
        }
        let n = (0..group).map(|g| 128 / self.stride(g)).sum::<usize>() + offset / size;
        (n <= (self.regs[0] & 127) as usize).then_some((n, size))
    }
    fn cs(&self, n: usize, i: usize) -> u32 {
        if self.released[n / 32].load(Ordering::Relaxed) & (1 << (n % 32)) != 0 {
            (self.regs[i] & !CODE) | (4 << 24)
        } else {
            self.regs[i]
        }
    }
    fn flag(&mut self, n: usize) {
        self.regs[FLAG[n / 32]] |= 1 << (n % 32);
    }
    pub(crate) fn attach_bus(
        &mut self,
        tx: Sender<CanFrame>,
        rx: Receiver<CanFrame>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(self.wire.is_none(), "FlexCAN already attached");
        self.wire = Some((tx, rx));
        Ok(())
    }
    pub(crate) fn enter_bus_off(&mut self) {
        self.off = true;
        self.regs[ESR] |= 0x24;
        self.regs[0x1c / 4] |= 255;
    }
    fn transmit(&mut self, n: usize, i: usize, width: usize) {
        let cs = self.regs[i];
        let extended = cs & IDE != 0;
        let fd = cs & EDL != 0;
        let remote = cs & RTR != 0;
        let dlc = ((cs >> 16) & 15) as u8;
        let len = if remote {
            0
        } else if fd {
            super::fdcan::dlc_to_len(dlc)
        } else {
            usize::from(dlc.min(8))
        };
        if len > (width - 2) * 4 || (fd && (remote || self.regs[0] & FDEN == 0)) {
            self.regs[ESR] |= 2;
            return;
        }
        let id = if extended {
            self.regs[i + 1] & 0x1fff_ffff
        } else {
            (self.regs[i + 1] >> 18) & 2047
        };
        let data = self.regs[i + 2..i + width]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .take(len)
            .collect();
        let frame = CanFrame {
            id,
            extended,
            fd,
            remote,
            bitrate_switch: fd && cs & BRS != 0,
            data,
        };
        self.regs[i] = (cs & !(CODE | 65535)) | (8 << 24) | self.stamp();
        self.flag(n);
        super::push_can_trace(&self.trace, &self.name, "tx", &frame);
        let loopback = self.regs[1] & (1 << 12) != 0;
        if self.regs[0] & (1 << 17) == 0 {
            let _ = self.receive(frame.clone());
        }
        if loopback {
            return;
        }
        if let Some((tx, _)) = &self.wire {
            let _ = tx.send(frame);
        } else {
            if self.tx_frames.len() == 64 {
                self.tx_frames.pop_front();
            }
            self.tx_frames.push_back(frame);
        }
    }
    pub(crate) fn receive(&mut self, frame: CanFrame) -> Result<(), CanRxRejection> {
        use CanRxRejection::*;
        if !self.running() {
            return Err(NotRunning);
        }
        if frame.fd && self.regs[0] & FDEN == 0 {
            return Err(FdOnClassicController);
        }
        super::push_can_trace(&self.trace, &self.name, "rx", &frame);
        let id = if frame.extended {
            frame.id & 0x1fff_ffff
        } else {
            (frame.id & 2047) << 18
        };
        let flags = if frame.extended { IDE } else { 0 } | if frame.remote { RTR } else { 0 };
        let mut matched = None;
        for (n, i, width) in self.slots() {
            let cs = self.cs(n, i);
            let code = (cs >> 24) & 15;
            if !matches!(code, 2 | 4 | 6) {
                continue;
            }
            let mask = if self.regs[0] & (1 << 16) != 0 {
                self.regs[0x880 / 4 + n]
            } else {
                self.regs[match n {
                    14 => 5,
                    15 => 6,
                    _ => 4,
                }]
            };
            if (self.regs[i + 1] ^ id) & mask & 0x1fff_ffff != 0 {
                continue;
            }
            let diff = cs ^ flags;
            if self.regs[0x34 / 4] & (1 << 16) != 0 {
                if ((diff & IDE) << 9 | (diff & RTR) << 11) & mask != 0 {
                    continue;
                }
            } else if diff & IDE != 0 {
                continue;
            }
            if self.locked.load(Ordering::Relaxed) == n {
                continue;
            }
            matched = Some((n, i, width, code != 4));
            if code == 4 {
                break;
            }
        }
        let Some((n, i, width, overrun)) = matched else {
            return Err(NoFilterMatch);
        };
        self.released[n / 32].fetch_and(!(1 << (n % 32)), Ordering::Relaxed);
        self.regs[i] = flags
            | if frame.fd { EDL } else { 0 }
            | if frame.bitrate_switch { BRS } else { 0 }
            | ((if overrun { 6 } else { 2 }) << 24)
            | (u32::from(super::fdcan::len_to_dlc(frame.data.len())) << 16)
            | self.stamp();
        self.regs[i + 1] = id;
        for (word, bytes) in self.regs[i + 2..i + width]
            .iter_mut()
            .zip(frame.data.chunks(4))
        {
            let mut chunk = [0; 4];
            chunk[..bytes.len()].copy_from_slice(bytes);
            *word = u32::from_be_bytes(chunk);
        }
        self.flag(n);
        // RX_OVERRUN replaces the previous payload. The new one was delivered.
        Ok(())
    }
    fn read_word(&self, i: usize) -> u32 {
        if i == 2 {
            let n = self.locked.swap(NONE, Ordering::Relaxed);
            if n != NONE {
                self.released[n / 32].fetch_or(1 << (n % 32), Ordering::Relaxed);
            }
            return self.stamp();
        }
        if let Some((n, _)) = self.mailbox(i) {
            let cs = self.cs(n, i);
            if matches!((cs >> 24) & 15, 2 | 6) {
                self.locked.store(n, Ordering::Relaxed);
            }
            return cs;
        }
        self.regs.get(i).copied().unwrap_or(0)
    }
    fn set_word(&mut self, i: usize, v: u32) {
        if i >= self.regs.len() {
            return;
        }
        if i == 0 {
            if v & RESET != 0 {
                self.reset();
            }
            let mut m = if v & RESET != 0 {
                FRZ | HALT | 15 | (v & MDIS)
            } else {
                v
            } & !(FRZACK | NOTRDY | LPMACK);
            if m & MDIS != 0 {
                m |= LPMACK | NOTRDY;
            } else if m & (FRZ | HALT) == FRZ | HALT {
                m |= FRZACK | NOTRDY;
            }
            self.regs[0] = m;
            return;
        }
        if FLAG.contains(&i) {
            self.regs[i] &= !v;
            return;
        }
        if i == ESR {
            self.regs[i] &= !(v & 0x3_0006);
            return;
        }
        if matches!(i, 1 | 13 | 20 | FDCTRL | 0x301) && self.regs[0] & FRZACK == 0 {
            return;
        }
        self.regs[i] = v;
        if let Some((n, width)) = self.mailbox(i) {
            self.released[n / 32].fetch_and(!(1 << (n % 32)), Ordering::Relaxed);
            if self.locked.load(Ordering::Relaxed) == n {
                self.locked.store(NONE, Ordering::Relaxed);
            }
            if self.running() && (v & CODE) == 12 << 24 {
                self.transmit(n, i, width);
            }
        }
    }
}

impl Peripheral for FlexCan {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
    fn attach_cycle_clock(&mut self, c: crate::CycleClock) {
        self.clock = Some(c);
    }
    fn bus_trace_handle(&self) -> Option<BusTrace> {
        Some(self.trace.clone())
    }
    fn attach_bus_trace(&mut self, name: &str, t: &BusTrace) {
        self.trace = t.clone();
        self.name = name.to_owned();
    }
    fn read(&self, o: u64) -> SimResult<u8> {
        Ok((self.read_word((o / 4) as usize) >> (8 * (o % 4))) as u8)
    }
    fn read_u32(&self, o: u64) -> SimResult<u32> {
        Ok(self.read_word((o / 4) as usize))
    }
    fn write_u32(&mut self, o: u64, v: u32) -> SimResult<()> {
        self.set_word((o / 4) as usize, v);
        Ok(())
    }
    fn write(&mut self, o: u64, v: u8) -> SimResult<()> {
        let i = (o / 4) as usize;
        let shift = (o % 4) * 8;
        let old = if FLAG.contains(&i) || i == ESR {
            0
        } else {
            self.regs.get(i).copied().unwrap_or(0)
        };
        self.set_word(i, (old & !(255 << shift)) | ((v as u32) << shift));
        Ok(())
    }
    fn tick(&mut self) -> PeripheralTickResult {
        if self.wire.is_none() && self.regs[0] & MDIS != 0 {
            return PeripheralTickResult::default();
        }
        if let Some(wire) = self.wire.take() {
            while let Ok(f) = wire.1.try_recv() {
                let _ = self.receive(f);
            }
            self.wire = Some(wire);
        }
        let mut result = PeripheralTickResult::with_irq(
            (self.regs[ESR] & 4 != 0 && self.regs[1] & (1 << 15) != 0)
                || (self.regs[ESR] & 2 != 0 && self.regs[1] & (1 << 14) != 0),
        );
        for g in 0..self.groups {
            if self.regs[FLAG[g]] & self.regs[MASK[g]] != 0 {
                if let Some(irq) = self.interrupts[g] {
                    result.explicit_irqs.get_or_insert_with(Vec::new).push(irq);
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn individual_mask_high_irq_lock_overrun_and_recovery() {
        let mut c = FlexCan::new(3, [Some(114), Some(115), Some(129)]);
        let settings = FRZ | (1 << 16) | 95;
        let slot = MB + 64 * 4;
        let frame = |value| CanFrame::classic(0x612, vec![value]);
        c.set_word(0, settings | HALT);
        assert_ne!(c.read_word(0) & FRZACK, 0);
        c.set_word(1, 1 << 15);
        c.set_word(MASK[2], 1);
        c.set_word(0x880 / 4 + 64, 0x7f0 << 18);
        c.set_word(slot + 1, 0x610 << 18);
        c.set_word(slot, 4 << 24);
        assert_eq!(c.receive(frame(1)), Err(CanRxRejection::NotRunning));
        c.set_word(0, settings);
        assert_eq!(
            c.receive(CanFrame::classic(0x622, vec![])),
            Err(CanRxRejection::NoFilterMatch)
        );
        c.receive(frame(1)).unwrap();
        c.receive(frame(2)).unwrap();
        assert_eq!(c.tick().explicit_irqs, Some(vec![129]));
        assert_eq!(c.read_word(slot) & CODE, 6 << 24);
        assert!(c.receive(frame(3)).is_err());
        assert_eq!(c.read_word(slot + 2), 2 << 24);
        c.read_word(2);
        c.write(0x74, 1).unwrap();
        assert_eq!(c.tick().explicit_irqs, None);
        c.receive(frame(3)).unwrap();
        assert_eq!(c.read_word(slot) & CODE, 2 << 24);
        c.enter_bus_off();
        assert!(c.receive(frame(4)).is_err());
        assert_eq!(c.read_word(ESR) & 0x24, 0x24);
        c.set_word(ESR, 4);
        assert!(!c.running());
        c.set_word(0, RESET);
        assert_eq!(c.read_word(ESR), 0);
        c.set_word(0, 15);
        assert!(c.running());
    }
    #[test]
    fn fd_region_tail_does_not_shift_next_group() {
        let mut c = FlexCan::new(2, [None; 3]);
        c.set_word(0, FRZ | HALT | FDEN | 31);
        c.set_word(FDCTRL, 3 << 16);
        c.set_word(0, FDEN | 31);
        assert_eq!(c.mailbox(MB + 126), None);
        assert_eq!(c.mailbox(MB + 128), Some((7, 4)));
        c.set_word(MB + 128 + 1, 0x7e0 << 18);
        c.set_word(MB + 128, 12 << 24);
        assert_eq!(c.tx_frames.pop_front().unwrap().id, 0x7e0);
        assert_eq!(c.read_word(FLAG[0]), 1 << 7);
    }
}
