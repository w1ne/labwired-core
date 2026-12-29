// SPDX-License-Identifier: MIT
//! RM0433 M_CAN register layout. Addresses are byte offsets in a single
//! per-machine SRAMCAN window. Counts and element sizes come from firmware.
use super::*;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub(crate) struct MessageRam(Arc<Mutex<Vec<u32>>>);
impl Default for MessageRam {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(vec![0; 0x2800 / 4])))
    }
}
impl Peripheral for MessageRam {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok((self.read_u32(offset & !3)? >> ((offset & 3) * 8)) as u8)
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if let Some(word) = self.0.lock().unwrap().get_mut((offset / 4) as usize) {
            let shift = (offset & 3) * 8;
            *word = (*word & !(255 << shift)) | (u32::from(value) << shift);
        }
        Ok(())
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get((offset / 4) as usize)
            .copied()
            .unwrap_or(0))
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if let Some(word) = self.0.lock().unwrap().get_mut((offset / 4) as usize) {
            *word = value;
        }
        Ok(())
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

#[derive(Default, Debug, serde::Serialize, serde::Deserialize)]
struct Fifo {
    config: u32,
    get: u32,
    put: u32,
    fill: u32,
    lost: bool,
}
impl Fifo {
    fn depth(&self) -> u32 {
        ((self.config >> 16) & 0x7f).min(64)
    }
    fn status(&self) -> u32 {
        self.fill
            | (self.get << 8)
            | (self.put << 16)
            | (u32::from(self.fill == self.depth() && self.fill != 0) << 24)
            | (u32::from(self.lost) << 25)
    }
    fn ack(&mut self, index: u32) {
        let n = self.depth();
        if index >= n {
            return;
        }
        let consumed = (index + n - self.get) % n + 1;
        if consumed <= self.fill {
            self.fill -= consumed;
            self.get = (index + 1) % n;
        }
    }
    // RFxN, RFxW, RFxF, RFxL share the same relative bit positions as TEF.
    fn commit(&mut self) -> u32 {
        let n = self.depth();
        self.put = (self.put + 1) % n;
        self.fill += 1;
        1 | (u32::from(self.fill == ((self.config >> 24) & 0x7f)) << 1)
            | (u32::from(self.fill == n) << 2)
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Layout {
    #[serde(skip)]
    ram: MessageRam,
    pub(super) it1: u32,
    sidfc: u32,
    xidfc: u32,
    rx: [Fifo; 2],
    rxesc: u32,
    rxbc: u32,
    ndat: [u32; 2],
    txbc: u32,
    txesc: u32,
    events: Fifo,
}
const MRAF: u32 = 1 << 17;
fn start(config: u32) -> usize {
    ((config & 0xfffc) >> 2) as usize
}
fn words(esc: u32) -> usize {
    [4, 5, 6, 7, 8, 10, 14, 18][(esc & 7) as usize]
}

impl Layout {
    pub(super) fn clear_lost(&mut self, bits: u32) {
        if bits & 8 != 0 {
            self.rx[0].lost = false;
        }
        if bits & 128 != 0 {
            self.rx[1].lost = false;
        }
        if bits & (1 << 15) != 0 {
            self.events.lost = false;
        }
    }
    pub(super) fn dedicated(&self) -> u32 {
        ((self.txbc >> 16) & 63).min(32)
    }
    pub(super) fn depth(&self) -> u32 {
        ((self.txbc >> 24) & 63).min(32 - self.dedicated())
    }
    pub(super) fn tx_count(&self) -> u32 {
        self.dedicated() + self.depth()
    }
    fn tx_base(&self, idx: usize) -> usize {
        start(self.txbc) + idx * words(self.txesc)
    }
    pub(super) fn decode(&self, idx: usize) -> Option<CanFrame> {
        let base = self.tx_base(idx);
        let ram = self.ram.0.lock().unwrap();
        Fdcan::decode_words(ram.get(base..base + words(self.txesc))?)
    }
    pub(super) fn tx_status(&self, pending: u32, get: u32, put: u32) -> u32 {
        let n = self.depth();
        let first = self.dedicated();
        let used = pending.checked_shr(first).unwrap_or(0).count_ones();
        let free = n.saturating_sub(used);
        if n == 0 {
            return 0;
        }
        free | ((first + get) << 8) | ((first + put) << 16) | (u32::from(free == 0) << 21)
    }
    pub(super) fn post_event(&mut self, idx: usize, stamp: u32) -> u32 {
        let mut ram = self.ram.0.lock().unwrap();
        let i = self.tx_base(idx);
        let Some(header) = ram.get(i..i + 2) else {
            return MRAF;
        };
        let (w0, w1) = (header[0], header[1]);
        if w1 & (1 << 23) == 0 {
            return 0;
        }
        let fifo = &mut self.events;
        if fifo.fill >= fifo.depth() {
            fifo.lost = true;
            return 1 << 15;
        }
        let base = start(fifo.config) + fifo.put as usize * 2;
        let Some(slot) = ram.get_mut(base..base + 2) else {
            return MRAF;
        };
        slot[0] = w0;
        slot[1] = (w1 & 0xff3f_0000) | (1 << 22) | (stamp & 0xffff);
        fifo.commit() << 12
    }
}

impl Fdcan {
    pub(crate) fn new_h7(ram: MessageRam, it1: u32) -> Self {
        Self {
            h7: Some(Box::new(Layout {
                ram,
                it1,
                ..Layout::default()
            })),
            message_ram: Vec::new(),
            ..Self::new()
        }
    }
    pub(super) fn read_h7(&self, offset: u64, h: &Layout) -> u32 {
        match offset {
            0x84 => h.sidfc,
            0x88 => h.xidfc,
            0x90 => self.xidam,
            0x98 => h.ndat[0],
            0x9c => h.ndat[1],
            0xa0 => h.rx[0].config,
            0xa4 => h.rx[0].status(),
            0xac => h.rxbc,
            0xb0 => h.rx[1].config,
            0xb4 => h.rx[1].status(),
            0xbc => h.rxesc,
            0xc0 => h.txbc,
            0xc4 => h.tx_status(self.txbrp, self.txfq_get, self.txfq_put),
            0xc8 => h.txesc,
            0xcc => self.txbrp,
            0xd8 => self.txbto,
            0xdc => self.txbcf,
            0xe0 => self.txbtie,
            0xe4 => self.txbcie,
            0xf0 => h.events.config,
            0xf4 => h.events.status(),
            _ => 0,
        }
    }
    pub(super) fn write_h7(&mut self, offset: u64, v: u32) {
        let unlocked = self.config_unlocked();
        let running = self.running();
        let h = self.h7.as_mut().unwrap();
        match offset {
            0x84 if unlocked => h.sidfc = v & 0xff_fffc,
            0x88 if unlocked => h.xidfc = v & 0x7f_fffc,
            0x90 if unlocked => self.xidam = v & 0x1fff_ffff,
            0x98 => h.ndat[0] &= !v,
            0x9c => h.ndat[1] &= !v,
            0xa0 | 0xb0 if unlocked => {
                h.rx[((offset - 0xa0) / 16) as usize] = Fifo {
                    config: v & 0xff7f_fffc,
                    ..Default::default()
                };
            }
            0xa8 => h.rx[0].ack(v & 63),
            0xb8 => h.rx[1].ack(v & 63),
            0xac if unlocked => h.rxbc = v & 0xfffc,
            0xbc if unlocked => h.rxesc = v & 0x777,
            0xc0 if unlocked => {
                h.txbc = v & 0x7f3f_fffc;
                self.txfq_get = 0;
                self.txfq_put = 0;
            }
            0xc8 if unlocked => h.txesc = v & 7,
            0xd0 if running => self.request_tx(v),
            0xd4 => {
                let cancelled = self.txbrp & v;
                self.txbcf |= cancelled;
                self.txbrp &= !cancelled;
                self.pending_tx.retain(|(bit, _)| bit & cancelled == 0);
                if cancelled & self.txbcie != 0 {
                    self.ir |= 1 << 10;
                }
            }
            0xe0 => self.txbtie = v,
            0xe4 => self.txbcie = v,
            0xf0 if unlocked => {
                h.events = Fifo {
                    config: (v & 0x3f00_fffc) | (((v >> 16) & 63).min(32) << 16),
                    ..Default::default()
                }
            }
            0xf8 => h.events.ack(v & 31),
            _ => {}
        }
    }
    pub(super) fn receive_h7(
        &mut self,
        frame: CanFrame,
    ) -> Result<(), crate::network::CanRxRejection> {
        use crate::network::CanRxRejection::*;
        if frame.fd && self.cccr & CCCR_FDOE == 0 {
            return Err(FdOnClassicController);
        }
        self.push_trace("rx", &frame);
        let h = self.h7.as_ref().unwrap();
        let ram = h.ram.clone();
        let mut mem = ram.0.lock().unwrap();
        let std = start(h.sidfc);
        let ext = start(h.xidfc);
        let std_len = ((h.sidfc >> 16) as usize).min(128);
        let ext_len = ((h.xidfc >> 16) as usize).min(64) * 2;
        if (std_len != 0 && std + std_len > mem.len())
            || (ext_len != 0 && ext + ext_len > mem.len())
        {
            self.ir |= MRAF;
            return Err(NoFilterMatch);
        }
        let route = self
            .filter_words(
                &frame,
                mem.get(std..std + std_len).unwrap_or_default(),
                mem.get(ext..ext + ext_len).unwrap_or_default(),
            )
            .ok_or(NoFilterMatch)?;
        let h = self.h7.as_mut().unwrap();
        let i = route.fifo as usize;
        let width = words(h.rxesc >> (4 * i.min(2)));
        if i >= 2 {
            let buffer = i - 2;
            let flag = 1 << (buffer % 32);
            let base = start(h.rxbc) + buffer * width;
            if h.ndat[buffer / 32] & flag != 0 {
                return Err(FifoFull);
            }
            let Some(slot) = mem.get_mut(base..base + width) else {
                self.ir |= MRAF;
                return Err(FifoFull);
            };
            Self::encode_words(slot, &frame, route.filter_index);
            h.ndat[buffer / 32] |= flag;
            self.ir |= 1 << 19;
            return Ok(());
        }
        let fifo = &mut h.rx[i];
        let n = fifo.depth();
        if n == 0 {
            return Err(NoFilterMatch);
        }
        let shift = i * 4;
        if fifo.fill >= n {
            if fifo.config >> 31 == 0 {
                fifo.lost = true;
                self.ir |= 8 << shift;
                return Err(FifoFull);
            }
            fifo.get = (fifo.get + 1) % n;
            fifo.fill -= 1;
        }
        let base = start(fifo.config) + fifo.put as usize * width;
        let Some(slot) = mem.get_mut(base..base + width) else {
            self.ir |= MRAF;
            return Err(FifoFull);
        };
        Self::encode_words(slot, &frame, route.filter_index);
        self.ir |= fifo.commit() << shift;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extended_fifo1_uses_shared_ram_and_routes_line_one() {
        let mut ram = MessageRam::default();
        let mut fd = Fdcan::new_h7(ram.clone(), 22);
        fd.write_reg(REG_CCCR, CCCR_CCE | CCCR_INIT);
        fd.write_reg(0x88, (1 << 16) | 0x80);
        fd.write_reg(0xb0, (1 << 16) | 0x100);
        fd.write_reg(0x80, 0x28);
        fd.write_reg(REG_IE, 1 << 4);
        fd.write_reg(REG_ILS, 1 << 4);
        fd.write_reg(REG_ILE, 3);
        fd.write_reg(REG_CCCR, 0);
        ram.write_u32(0x80, (2 << 29) | 0x12_3456).unwrap();
        ram.write_u32(0x84, (2 << 30) | 0x1fff_ffff).unwrap();
        ram.write_u32(0x110, 0xfeed_beef).unwrap();
        let mut frame = CanFrame::classic(0x12_3456, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        frame.extended = true;
        assert!(fd.receive_frame(frame.clone()));
        assert!(!fd.receive_frame(frame.clone()));
        assert_eq!(fd.read_reg(0xb4), 0x0300_0001);
        assert_eq!(ram.read_u32(0x108).unwrap(), 0x04030201);
        assert_eq!(ram.read_u32(0x110).unwrap(), 0xfeed_beef);
        let tick = fd.tick();
        assert!(!tick.irq);
        assert_eq!(tick.explicit_irqs, Some(vec![22]));
        fd.write_reg(0xb8, 0);
        fd.write_reg(REG_IR, 0xf0);
        assert_eq!(fd.read_reg(0xb4), 0);
        assert!(!fd.irq_level_held());
        assert!(fd.receive_frame(frame));
    }

    #[test]
    fn invalid_tx_section_never_reads_beyond_sramcan() {
        let mut fd = Fdcan::new_h7(MessageRam::default(), 21);
        fd.write_reg(REG_CCCR, CCCR_CCE | CCCR_INIT);
        fd.write_reg(0xc0, (1 << 24) | 0x27fc);
        fd.write_reg(REG_CCCR, 0);
        fd.write_reg(0xd0, 1);
        fd.tick();
        assert_eq!(fd.read_reg(REG_IR), MRAF);
        assert_eq!(fd.read_reg(0xd8), 0);
    }
}
