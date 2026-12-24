// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! RP2040 I2C — Synopsys DesignWare APB I2C (`DW_apb_i2c`, datasheet §4.3).
//!
//! Master path with attached slaves (matrix kits). Supports:
//! - Arduino Wire (poll TX_ABRT / STATUS)
//! - Zephyr `i2c_dw` (INT: TX_EMPTY + STOP_DET after DATA_CMD)
//!
//! Zephyr init requires `IC_COMP_TYPE == 0x44570140`.

use crate::peripherals::i2c::I2cDevice;
use crate::{Peripheral, PeripheralTickResult, SimResult};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// Line order for this controller's published wire; the FUNCSEL pad table
/// routes SCL/SDA pads to these indices.
pub(crate) const I2C_LINES: &[&str] = &["SCL", "SDA"];
pub(crate) const LINE_SCL: usize = 0;
pub(crate) const LINE_SDA: usize = 1;

const FIFO_DEPTH: usize = 16;
const CON_TX_EMPTY_CTRL: u32 = 1 << 8;
const IC_CON: u64 = 0x00;
/// Standard-speed SCL high/low counts, in IC_CLK (= clk_sys) periods.
const IC_SS_SCL_HCNT: u64 = 0x14;
const IC_SS_SCL_LCNT: u64 = 0x18;
/// Fast-speed counts, selected by IC_CON.SPEED == 2 (the SDK's default).
const IC_FS_SCL_HCNT: u64 = 0x1c;
const IC_FS_SCL_LCNT: u64 = 0x20;
const IC_TAR: u64 = 0x04;
const IC_DATA_CMD: u64 = 0x10;
const IC_INTR_STAT: u64 = 0x2c;
const IC_INTR_MASK: u64 = 0x30;
const IC_RAW_INTR_STAT: u64 = 0x34;
const IC_CLR_TX_ABRT: u64 = 0x54;
const IC_CLR_ACTIVITY: u64 = 0x5c;
const IC_CLR_STOP_DET: u64 = 0x60;
const IC_ENABLE: u64 = 0x6c;
const IC_STATUS: u64 = 0x70;
const IC_TXFLR: u64 = 0x74;
const IC_RXFLR: u64 = 0x78;
const IC_TX_ABRT_SOURCE: u64 = 0x80;
const IC_COMP_TYPE: u64 = 0xfc;
const IC_COMP_TYPE_MAGIC: u32 = 0x4457_0140;

// RAW / MASK interrupt bits (DW_apb_i2c).
const INTR_TX_EMPTY: u32 = 1 << 4;
const INTR_TX_ABRT: u32 = 1 << 6;
const INTR_ACTIVITY: u32 = 1 << 8;
const INTR_STOP_DET: u32 = 1 << 9;

const ABRT_7B_ADDR_NOACK: u32 = 1 << 0;
const ENABLE_ENABLE: u32 = 1 << 0;

const STATUS_ACTIVITY: u32 = 1 << 0;
const STATUS_TFNF: u32 = 1 << 1;
const STATUS_TFE: u32 = 1 << 2;
const STATUS_RFNE: u32 = 1 << 3;
const STATUS_RFF: u32 = 1 << 4;
const STATUS_MST_ACTIVITY: u32 = 1 << 5;

const DATA_CMD_READ: u32 = 1 << 8;
const DATA_CMD_STOP: u32 = 1 << 9;
const DATA_CMD_RESTART: u32 = 1 << 10;

#[derive(Clone, Copy)]
struct Command {
    addr: u8,
    value: u32,
}

struct InFlight {
    cmd: Command,
    device: Option<usize>,
    /// Cycle its first bit period opened.
    start: u64,
    due: u64,
}

#[derive(Default)]
pub struct Rp2040I2c {
    enable: u32,
    tar: u32,
    con: u32,
    ss_scl_hcnt: u32,
    ss_scl_lcnt: u32,
    fs_scl_hcnt: u32,
    fs_scl_lcnt: u32,
    /// Wire levels published to FUNCSEL-routed SCL/SDA pads, so a logic
    /// analyzer clipped to this bus measures a waveform instead of a flat line.
    lines: Option<std::sync::Arc<crate::peripherals::pad_lines::PadLines>>,
    /// Address and direction held across commands without STOP.
    transfer: Option<(u8, bool)>,
    tx: VecDeque<Command>,
    rx: RefCell<VecDeque<u8>>,
    active: Option<InFlight>,
    walk_cycle: u64,
    intr_mask: u32,
    raw_intr: Cell<u32>,
    tx_abrt_source: Cell<u32>,
    attached_devices: Vec<RefCell<Box<dyn I2cDevice>>>,
    /// Held-level event chain (see the `impl Peripheral` docs). Monotonic token
    /// so a stale in-flight event from a previous arm is ignored.
    arm_seq: u32,
    scheduled: Option<u64>,
    clock: Option<crate::CycleClock>,
    /// The bit-level engine used on a world `gpio_net` (see `i2c_net`).
    net: net::DwNet,
}

impl std::fmt::Debug for Rp2040I2c {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rp2040I2c")
            .field("enable", &self.enable)
            .field("tar", &self.tar)
            .field("slaves", &self.attached_devices.len())
            .finish()
    }
}

impl Rp2040I2c {
    pub fn new() -> Self {
        Self::default()
    }

    /// The shared pad-line cell for this controller, created on first use at
    /// bus wiring time. An open-drain bus with pull-ups idles high.
    pub(crate) fn pad_lines_arc(
        &mut self,
    ) -> std::sync::Arc<crate::peripherals::pad_lines::PadLines> {
        use crate::peripherals::pad_lines::PadLines;
        self.lines
            .get_or_insert_with(|| {
                let lines = PadLines::new(I2C_LINES, &[true, true]);
                // On a world net both lines are open drain, released until
                // the bit engine (`i2c_net`) pulls one low.
                for line in [LINE_SCL, LINE_SDA] {
                    lines.set_net_idle(line, crate::peripherals::pad_lines::LineDrive::OpenDrain);
                }
                std::sync::Arc::new(lines)
            })
            .clone()
    }

    /// Engine cycles in one SCL period, from the controller's own timing
    /// registers. `IC_CON.SPEED` (bits [2:1]) picks the standard-mode or
    /// fast-mode count pair; both count `clk_sys` periods, which is the
    /// engine's cycle axis. Zero retains instantaneous untimed transfers.
    fn scl_period(&self) -> u64 {
        let fast = (self.con >> 1) & 0b11 >= 2;
        let (h, l) = if fast {
            (self.fs_scl_hcnt, self.fs_scl_lcnt)
        } else {
            (self.ss_scl_hcnt, self.ss_scl_lcnt)
        };
        u64::from(h + l)
    }

    /// Put one finished command on the routed pads, at the cycles it occupied.
    /// See [`crate::peripherals::i2c_waveform`] for what a narrated waveform
    /// does and does not model. No programmed SCL rate, no waveform.
    fn narrate(
        &self,
        start: u64,
        address: Option<(u8, bool)>,
        data: Option<(u8, bool)>,
        stop: bool,
    ) {
        use crate::peripherals::i2c_waveform::I2cNarrator;
        let (Some(lines), period @ 1..) = (&self.lines, self.scl_period()) else {
            return;
        };
        let mut wave = I2cNarrator::resume(LINE_SCL, LINE_SDA, period, lines);
        if let Some((byte, acked)) = address {
            wave.start();
            wave.frame(byte, acked);
        }
        if let Some((byte, acked)) = data {
            wave.frame(byte, acked);
        }
        if stop {
            wave.stop();
        }
        wave.emit_starting_at(lines, start);
    }

    pub(crate) fn push_slave(&mut self, device: Box<dyn I2cDevice>) {
        self.attached_devices.push(RefCell::new(device));
    }

    /// Borrow attached slaves (browser sensor readback / inspect).
    pub fn attached_devices(&self) -> &[RefCell<Box<dyn I2cDevice>>] {
        &self.attached_devices
    }

    /// Resolve the attached device that answers to `addr7`. Uses
    /// `claims_address` (not `address()`) so a bus switch can answer for the
    /// devices behind its enabled channels — see
    /// [`crate::peripherals::i2c::I2cDevice::claims_address`].
    fn device_for(&self, addr7: u8) -> Option<usize> {
        self.attached_devices
            .iter()
            .position(|d| d.borrow().claims_address(addr7))
    }

    fn set_raw(&self, bits: u32) {
        self.raw_intr.set(self.raw_intr.get() | bits);
    }

    fn clr_raw(&self, bits: u32) {
        self.raw_intr.set(self.raw_intr.get() & !bits);
    }

    fn raw(&self) -> u32 {
        if self.net_mode() {
            return self.net_raw();
        }
        let mut raw = self.raw_intr.get();
        if self.tx.len() as u32 <= self.net.tx_tl
            && (self.con & CON_TX_EMPTY_CTRL == 0 || self.active.is_none())
        {
            raw |= INTR_TX_EMPTY;
        }
        if self.rx.borrow().len() as u32 > self.net.rx_tl {
            raw |= net::INTR_RX_FULL;
        }
        raw
    }

    fn irq_pending(&self) -> bool {
        self.raw() & self.intr_mask != 0
    }

    fn now(&self) -> u64 {
        self.clock
            .as_ref()
            .filter(|clock| clock.scheduler_enabled())
            .map_or(self.walk_cycle, crate::CycleClock::now)
    }

    fn needs_address(&self, cmd: Command) -> bool {
        cmd.value & DATA_CMD_RESTART != 0
            || self.transfer != Some((cmd.addr, cmd.value & DATA_CMD_READ != 0))
    }

    fn launch(&mut self, cmd: Command, now: u64) {
        let device = self.device_for(cmd.addr);
        // Bit periods on the wire: nine per frame including ACK, one for START
        // (two when repeated: SDA is released first), two for STOP and the bus
        // free time after it. An address NACK skips data and forces STOP.
        let mut bits = if device.is_some() { 9 } else { 0 };
        if self.needs_address(cmd) {
            bits += 9 + if self.transfer.is_some() { 2 } else { 1 };
        }
        if device.is_none() || cmd.value & DATA_CMD_STOP != 0 {
            bits += 2;
        }
        self.set_raw(INTR_ACTIVITY);
        self.active = Some(InFlight {
            cmd,
            device,
            start: now,
            due: now + bits * self.scl_period(),
        });
    }

    fn advance_to(&mut self, now: u64) {
        // Carry overshoot into the next byte on batched ticks.
        while self.active.as_ref().is_some_and(|a| a.due <= now) {
            let InFlight {
                cmd,
                device,
                start: opened,
                due,
            } = self.active.take().unwrap();
            let read = cmd.value & DATA_CMD_READ != 0;
            let stop = cmd.value & DATA_CMD_STOP != 0;
            let start = self.needs_address(cmd);
            let address = start.then_some(((cmd.addr << 1) | u8::from(read), device.is_some()));
            let Some(idx) = device else {
                // A NACK forces STOP even on a no-stop SDK write.
                self.set_raw(INTR_TX_ABRT | INTR_STOP_DET);
                self.tx_abrt_source.set(ABRT_7B_ADDR_NOACK);
                self.tx.clear();
                self.rx.get_mut().clear();
                self.transfer = None;
                self.narrate(opened, address, None, true);
                break;
            };
            let dev = self.attached_devices[idx].get_mut();
            dev.select_address(cmd.addr);
            if start {
                dev.start();
                self.transfer = Some((cmd.addr, read));
            }
            let data = if read {
                let byte = dev.read();
                if self.rx.get_mut().len() < FIFO_DEPTH {
                    self.rx.get_mut().push_back(byte);
                } else {
                    self.set_raw(net::INTR_RX_OVER);
                }
                (byte, !stop)
            } else {
                dev.write(cmd.value as u8);
                (cmd.value as u8, true)
            };
            self.narrate(opened, address, Some(data), stop);
            if stop {
                self.attached_devices[idx].get_mut().stop();
                self.transfer = None;
                self.set_raw(INTR_STOP_DET);
            }
            if let Some(next) = self.tx.pop_front() {
                self.launch(next, due);
            }
        }
    }

    fn next_event(&self, now: u64) -> Option<u64> {
        if self.irq_pending() {
            Some(now + 1)
        } else {
            self.active.as_ref().map(|a| a.due.max(now + 1))
        }
    }
}

impl Peripheral for Rp2040I2c {
    /// This controller hosts attachable I²C slaves, so it opts into the
    /// machine's central device-time drive. Before Phase A the drive had no
    /// source on this family and the opt-in would have been inert, which is why
    /// it was missing; with the derived `cpu_hz` clock it is load-bearing —
    /// without it every `data_ready` / `delay_us` device on this chip stays
    /// always-ready.
    fn drives_central_i2c_time(&self) -> bool {
        true
    }

    fn advance_attached_i2c_us(&mut self, us: u64) {
        if us == 0 {
            return;
        }
        for cell in &self.attached_devices {
            cell.borrow_mut().advance_time_us(us);
        }
    }

    /// Tier 2: collect this controller's attached devices' pin drives.
    fn drain_attached_pin_drives(&mut self, out: &mut Vec<(String, String, bool)>) {
        for cell in &self.attached_devices {
            crate::peripherals::device::drain_i2c_pin_drives(&mut **cell.borrow_mut(), out);
        }
    }

    fn line_names(&self) -> &'static [&'static str] {
        I2C_LINES
    }

    fn wire_input_edge(&mut self, line: usize, level: bool, cycle: u64) -> bool {
        self.net_edge(line, level, cycle)
    }

    fn unpublished_pad_edges_from(&self) -> Option<u64> {
        self.lines.as_ref().filter(|lines| lines.watched())?;
        self.active.as_ref().map(|a| a.start)
    }

    fn attach_cycle_clock(&mut self, clock: crate::CycleClock) {
        self.clock = Some(clock);
    }

    fn wire_lines(&self) -> Option<&crate::peripherals::pad_lines::PadLines> {
        self.lines.as_deref()
    }

    /// One event chain services both transfer deadlines and held IRQ levels.
    /// Masked polling still needs a completion event on walk-free buses.
    fn uses_scheduler(&self) -> bool {
        true
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        // On a net the wire engine keeps its own timed steps armed.
        let mut events = if self.net_mode() {
            self.net_take_events()
        } else {
            Vec::new()
        };
        let now = self.now();
        if let Some(due) = self.next_event(now) {
            if self.scheduled.is_none_or(|old| due < old) {
                self.arm_seq = self.arm_seq.wrapping_add(1);
                self.scheduled = Some(due);
                // The bus adds one cycle when harvesting MMIO events.
                events.push((due - now - 1, self.arm_seq));
            }
        }
        events
    }

    fn on_event(
        &mut self,
        event_token: u32,
        sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        let now = sched.now();
        if event_token == net::NET_TOKEN {
            return self.net_on_event(now);
        }
        if event_token != self.arm_seq {
            return crate::sched::EventResult::default();
        }
        self.advance_to(now);
        self.scheduled = self.next_event(now);
        crate::sched::EventResult {
            raise_own_irq: self.irq_pending(),
            reschedule_delay: self.scheduled.map(|due| due - now),
            ..Default::default()
        }
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn for_each_attached_device(&self, f: &mut dyn FnMut(crate::inspect::AttachedDeviceRef<'_>)) {
        for cell in &self.attached_devices {
            crate::inspect::visit_i2c_device(&**cell.borrow(), f);
        }
    }

    /// Stimulus reachability: a BME280 on i2c0 must answer `set_input`
    /// (`temperature`, ...) like it does on every other I2C controller. The
    /// trait default returns false, which made every RP2040 I2C sensor
    /// undrivable ("no attached input device exposes channel 'temperature'")
    /// while firmware read it fine.
    fn for_each_attached_sim_input(
        &mut self,
        f: &mut dyn FnMut(&mut dyn crate::sim_input::SimInput) -> bool,
    ) -> bool {
        for cell in &self.attached_devices {
            if cell.borrow_mut().for_each_sim_input(f) {
                return true;
            }
        }
        false
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        if self.net_mode() {
            let val = match offset {
                IC_DATA_CMD => Some(self.net_pop_rx()),
                IC_STATUS => Some(self.net_status()),
                IC_RAW_INTR_STAT => Some(self.net_raw()),
                IC_INTR_STAT => Some(self.net_raw() & self.intr_mask),
                _ => self
                    .net_read_clear(offset)
                    .or_else(|| self.net_read_reg(offset)),
            };
            if let Some(val) = val {
                return Ok(val);
            }
        }
        let val = match offset {
            IC_CON => self.con,
            IC_SS_SCL_HCNT => self.ss_scl_hcnt,
            IC_SS_SCL_LCNT => self.ss_scl_lcnt,
            IC_FS_SCL_HCNT => self.fs_scl_hcnt,
            IC_FS_SCL_LCNT => self.fs_scl_lcnt,
            IC_TAR => self.tar,
            IC_ENABLE => self.enable,
            IC_INTR_MASK => self.intr_mask,
            IC_RAW_INTR_STAT => self.raw(),
            IC_INTR_STAT => self.raw() & self.intr_mask,
            IC_CLR_TX_ABRT => {
                self.clr_raw(INTR_TX_ABRT);
                self.tx_abrt_source.set(0);
                0
            }
            IC_CLR_ACTIVITY => {
                self.clr_raw(INTR_ACTIVITY);
                0
            }
            IC_CLR_STOP_DET => {
                self.clr_raw(INTR_STOP_DET);
                0
            }
            net::IC_RX_TL => self.net.rx_tl,
            net::IC_TX_TL => self.net.tx_tl,
            net::IC_CLR_INTR => {
                self.raw_intr.set(0);
                self.tx_abrt_source.set(0);
                0
            }
            net::IC_CLR_RX_OVER => {
                self.clr_raw(net::INTR_RX_OVER);
                0
            }
            IC_DATA_CMD => self.rx.borrow_mut().pop_front().unwrap_or(0xFF) as u32,
            IC_STATUS => {
                let mut s = 0;
                if self.tx.len() < FIFO_DEPTH {
                    s |= STATUS_TFNF;
                }
                if self.tx.is_empty() {
                    s |= STATUS_TFE;
                }
                if self.active.is_some() || self.transfer.is_some() {
                    s |= STATUS_ACTIVITY | STATUS_MST_ACTIVITY;
                }
                let rx = self.rx.borrow().len();
                if rx > 0 {
                    s |= STATUS_RFNE;
                }
                if rx == FIFO_DEPTH {
                    s |= STATUS_RFF;
                }
                s
            }
            IC_TXFLR => self.tx.len() as u32,
            IC_RXFLR => self.rx.borrow().len() as u32,
            IC_TX_ABRT_SOURCE => self.tx_abrt_source.get(),
            IC_COMP_TYPE => IC_COMP_TYPE_MAGIC,
            _ => {
                crate::census_reg!("rp2040.i2c:Rp2040I2c", offset, "read");
                0
            }
        };
        Ok(val)
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if self.net_mode() && self.net_write(offset, value) {
            return Ok(());
        }
        match offset {
            IC_CON => self.con = value,
            IC_SS_SCL_HCNT => self.ss_scl_hcnt = value & 0xFFFF,
            IC_SS_SCL_LCNT => self.ss_scl_lcnt = value & 0xFFFF,
            IC_FS_SCL_HCNT => self.fs_scl_hcnt = value & 0xFFFF,
            IC_FS_SCL_LCNT => self.fs_scl_lcnt = value & 0xFFFF,
            IC_TAR => self.tar = value & 0x3FF,
            IC_INTR_MASK => self.intr_mask = value,
            net::IC_RX_TL => self.net.rx_tl = value.min(FIFO_DEPTH as u32 - 1),
            net::IC_TX_TL => self.net.tx_tl = value.min(FIFO_DEPTH as u32 - 1),
            IC_ENABLE => {
                self.enable = value;
                if value & ENABLE_ENABLE == 0 {
                    self.active = None;
                    self.transfer = None;
                    self.tx.clear();
                    self.rx.get_mut().clear();
                    // Disabling the block releases the bus.
                    if let Some(lines) = self.lines.as_ref().filter(|l| !l.any_on_net()) {
                        lines.set_line(LINE_SCL, true);
                        lines.set_line(LINE_SDA, true);
                    }
                }
            }
            IC_DATA_CMD => {
                if self.enable & ENABLE_ENABLE == 0 {
                    return Ok(());
                }
                if self.raw_intr.get() & INTR_TX_ABRT != 0 {
                    if self.scl_period() != 0 {
                        return Ok(());
                    }
                    // Legacy untimed callers retry without reading CLR_TX_ABRT.
                    self.clr_raw(INTR_TX_ABRT);
                    self.tx_abrt_source.set(0);
                }
                let cmd = Command {
                    addr: (self.tar & 0x7f) as u8,
                    value,
                };
                if self.active.is_none() {
                    let now = self.now();
                    self.launch(cmd, now);
                    self.advance_to(now);
                } else if self.tx.len() < FIFO_DEPTH {
                    self.tx.push_back(cmd);
                }
            }
            _ => {
                crate::census_reg!("rp2040.i2c:Rp2040I2c", offset, "write");
            }
        }
        Ok(())
    }

    fn read_u16(&self, offset: u64) -> SimResult<u16> {
        Ok((self.read_u32(offset & !3)? >> ((offset & 3) * 8)) as u16)
    }

    fn write_u16(&mut self, offset: u64, value: u16) -> SimResult<()> {
        if offset == IC_DATA_CMD {
            return self.write_u32(offset, u32::from(value));
        }
        self.write(offset, value as u8)?;
        self.write(offset + 1, (value >> 8) as u8)
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let word = self.read_u32(offset & !0x3)?;
        Ok((word >> ((offset & 0x3) * 8)) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let aligned = offset & !0x3;
        let shift = (offset & 0x3) * 8;
        // DATA_CMD reads consume RX data. Never read-modify-write the FIFO.
        if aligned == IC_DATA_CMD {
            return self.write_u32(aligned, u32::from(value) << shift);
        }
        let cur = self.read_u32(aligned)?;
        let new = (cur & !(0xFF << shift)) | ((value as u32) << shift);
        self.write_u32(aligned, new)
    }

    fn tick(&mut self) -> PeripheralTickResult {
        self.tick_elapsed(1)
    }

    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        if self.net_mode() {
            self.net_tick();
        } else {
            self.walk_cycle += cycles;
            self.advance_to(self.walk_cycle);
        }
        PeripheralTickResult {
            irq: self.irq_pending(),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_i2c() -> Rp2040I2c {
        let mut i2c = Rp2040I2c::new();
        i2c.write_u32(IC_ENABLE, ENABLE_ENABLE).unwrap();
        i2c
    }

    /// pico-sdk `i2c_write_blocking_internal`, register for register: write
    /// a byte, spin on IC_RAW_INTR_STAT for TX_EMPTY, read TX_ABRT_SOURCE,
    /// and on an abort spin again for STOP_DET. Returns the abort source, or
    /// None when the STOP_DET spin did not end (the hang the twin had).
    fn sdk_write_blocking(
        i2c: &mut Rp2040I2c,
        addr: u32,
        bytes: &[u8],
        nostop: bool,
    ) -> Option<u32> {
        const SPIN_CAP: usize = 10_000;
        i2c.write_u32(IC_ENABLE, 0).unwrap();
        i2c.write_u32(IC_TAR, addr).unwrap();
        i2c.write_u32(IC_ENABLE, ENABLE_ENABLE).unwrap();
        for (i, b) in bytes.iter().enumerate() {
            let last = i == bytes.len() - 1;
            let stop = if last && !nostop { DATA_CMD_STOP } else { 0 };
            i2c.write_u32(IC_DATA_CMD, u32::from(*b) | stop).unwrap();
            let mut spins = 0;
            while i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_EMPTY == 0 {
                spins += 1;
                if spins > SPIN_CAP {
                    return None;
                }
            }
            let reason = i2c.read_u32(IC_TX_ABRT_SOURCE).unwrap();
            if reason != 0 {
                i2c.read_u32(IC_CLR_TX_ABRT).unwrap();
            }
            if reason != 0 || (last && !nostop) {
                let mut spins = 0;
                while i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_STOP_DET == 0 {
                    spins += 1;
                    if spins > SPIN_CAP {
                        return None;
                    }
                }
                i2c.read_u32(IC_CLR_STOP_DET).unwrap();
            }
            if reason != 0 {
                return Some(reason);
            }
        }
        Some(0)
    }

    #[test]
    fn sdk_timing_queues_reads_until_their_ack_cycles() {
        struct Counter(u8);
        impl I2cDevice for Counter {
            fn address(&self) -> u8 {
                0x40
            }
            fn write(&mut self, _: u8) {}
            fn read(&mut self) -> u8 {
                self.0 += 1;
                self.0
            }
        }
        let mut i2c = enabled_i2c();
        i2c.push_slave(Box::new(Counter(0)));
        i2c.write_u32(IC_TAR, 0x40).unwrap();
        i2c.write_u32(IC_CON, 0x165).unwrap(); // fast, TX_EMPTY_CTRL
        i2c.write_u32(IC_FS_SCL_HCNT, 125).unwrap();
        i2c.write_u32(IC_FS_SCL_LCNT, 188).unwrap();
        i2c.write_u32(IC_INTR_MASK, INTR_STOP_DET).unwrap();
        i2c.write_u32(IC_DATA_CMD, DATA_CMD_READ).unwrap();
        i2c.write_u32(IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP)
            .unwrap();
        assert_eq!(i2c.read_u32(IC_TXFLR).unwrap(), 1);
        assert_eq!(i2c.read_u32(IC_STATUS).unwrap() & STATUS_TFE, 0);
        // START, address and data; then data, STOP and bus free.
        assert!(!i2c.tick_elapsed(19 * 313 - 1).irq);
        assert_eq!(i2c.read_u32(IC_RXFLR).unwrap(), 0);
        assert!(!i2c.tick().irq);
        assert_eq!(i2c.read_u32(IC_RXFLR).unwrap(), 1);
        assert_eq!(i2c.read_u32(IC_TXFLR).unwrap(), 0);
        assert!(!i2c.tick_elapsed(11 * 313 - 1).irq);
        assert_eq!(i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_EMPTY, 0);
        assert!(i2c.tick().irq);
        assert_ne!(i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_EMPTY, 0);
        assert_eq!(i2c.read_u16(IC_DATA_CMD).unwrap(), 1);
        assert_eq!(i2c.read_u32(IC_DATA_CMD).unwrap(), 2);
        i2c.read_u32(IC_CLR_STOP_DET).unwrap();
        assert!(!i2c.tick().irq);
    }

    #[test]
    fn nacked_write_without_stop_bit_still_ends_with_stop_det() {
        // Wire.beginTransmission(0x50); Wire.write(0); Wire.endTransmission()
        // with nothing at 0x50: a multi-byte write NACKs on its first byte,
        // which carries no STOP bit. Real silicon aborts and issues STOP.
        let mut i2c = Rp2040I2c::new();
        assert_eq!(
            sdk_write_blocking(&mut i2c, 0x50, &[0x00, 0x01], false),
            Some(ABRT_7B_ADDR_NOACK)
        );
        // A repeated-start (nostop) probe of one byte, likewise.
        let mut i2c = Rp2040I2c::new();
        assert_eq!(
            sdk_write_blocking(&mut i2c, 0x50, &[0x00], true),
            Some(ABRT_7B_ADDR_NOACK)
        );
    }

    #[test]
    fn unacked_transfer_aborts_with_addr_nack() {
        let mut i2c = enabled_i2c();
        assert_eq!(i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_ABRT, 0);
        i2c.write_u32(IC_DATA_CMD, 0xDE | DATA_CMD_STOP).unwrap();
        assert_ne!(i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_ABRT, 0);
        assert_ne!(
            i2c.read_u32(IC_TX_ABRT_SOURCE).unwrap() & ABRT_7B_ADDR_NOACK,
            0
        );
    }

    #[test]
    fn attached_slave_acks_write_and_stop_det() {
        struct Dev {
            addr: u8,
            last: Cell<u8>,
        }
        impl I2cDevice for Dev {
            fn address(&self) -> u8 {
                self.addr
            }
            fn read(&mut self) -> u8 {
                0
            }
            fn write(&mut self, data: u8) {
                self.last.set(data);
            }
        }
        let mut i2c = enabled_i2c();
        i2c.push_slave(Box::new(Dev {
            addr: 0x40,
            last: Cell::new(0),
        }));
        i2c.intr_mask = INTR_TX_EMPTY | INTR_STOP_DET | INTR_TX_ABRT;
        i2c.write_u32(IC_TAR, 0x40).unwrap();
        i2c.write_u32(IC_DATA_CMD, 0xAB | DATA_CMD_STOP).unwrap();
        assert_eq!(i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_ABRT, 0);
        assert_ne!(i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_STOP_DET, 0);
        assert_ne!(i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_EMPTY, 0);
        assert!(i2c.tick().irq);
    }

    /// A two-byte read with no routed pads (no logic analyzer, `lines` None)
    /// STARTs the slave once, so a pointer-phase sensor returns hi then lo.
    /// The transfer state used to come from the waveform buffer, which stays
    /// empty without pads: every byte re-STARTed the slave and an INA219 read
    /// back 0x3939 for 0x399F (arduino-pico Wire on the Pico 2 twin).
    #[test]
    fn multi_byte_read_without_routed_pads_starts_the_slave_once() {
        struct Reg {
            idx: usize,
            starts: std::sync::Arc<std::sync::atomic::AtomicU32>,
        }
        impl I2cDevice for Reg {
            fn address(&self) -> u8 {
                0x40
            }
            fn start(&mut self) {
                self.idx = 0;
                self.starts
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            fn read(&mut self) -> u8 {
                let b = [0x39, 0x9F][self.idx % 2];
                self.idx += 1;
                b
            }
            fn write(&mut self, _data: u8) {}
        }
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let mut i2c = enabled_i2c();
        assert!(i2c.lines.is_none(), "no pads routed in this test");
        i2c.push_slave(Box::new(Reg {
            idx: 0,
            starts: starts.clone(),
        }));
        i2c.write_u32(IC_TAR, 0x40).unwrap();
        i2c.write_u32(IC_DATA_CMD, DATA_CMD_READ).unwrap();
        let hi = i2c.read_u32(IC_DATA_CMD).unwrap();
        i2c.write_u32(IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP)
            .unwrap();
        let lo = i2c.read_u32(IC_DATA_CMD).unwrap();
        assert_eq!((hi, lo), (0x39, 0x9F));
        assert_eq!(
            starts.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "one START per transaction"
        );
        // After the STOP, the next transaction STARTs again.
        i2c.write_u32(IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP)
            .unwrap();
        assert_eq!(i2c.read_u32(IC_DATA_CMD).unwrap(), 0x39);
        assert_eq!(starts.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    /// Four sensors at ONE fixed address behind a TCA9548A, on the RP2040's
    /// DesignWare controller. Guards the same resolution seam as the nRF52 and
    /// STM32 tests: `device_for` must ask `claims_address`, not compare
    /// `address()` and take the first hit.
    #[test]
    fn four_same_address_sensors_behind_a_bus_switch_are_each_reachable() {
        use crate::peripherals::components::tca9548a::Tca9548a;

        struct Tag(u8);
        impl I2cDevice for Tag {
            fn address(&self) -> u8 {
                0x13
            }
            fn read(&mut self) -> u8 {
                self.0
            }
            fn write(&mut self, _data: u8) {}
        }

        let mut mux = Tca9548a::new(0x70);
        for ch in 0..4u8 {
            mux.attach(ch, Box::new(Tag(0xA0 + ch))).unwrap();
        }

        let mut i2c = enabled_i2c();
        i2c.push_slave(Box::new(mux));

        // Reset state: no channel enabled, so 0x13 is on no reachable segment.
        i2c.write_u32(IC_TAR, 0x13).unwrap();
        i2c.write_u32(IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP)
            .unwrap();
        assert_ne!(
            i2c.read_u32(IC_TX_ABRT_SOURCE).unwrap() & ABRT_7B_ADDR_NOACK,
            0,
            "an unselected sensor must NACK like an empty bus"
        );

        for ch in 0..4u8 {
            // Select the channel on the switch.
            i2c.write_u32(IC_TAR, 0x70).unwrap();
            i2c.write_u32(IC_DATA_CMD, (1u32 << ch) | DATA_CMD_STOP)
                .unwrap();
            assert_eq!(
                i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_ABRT,
                0,
                "the switch must ACK its own address"
            );

            // Read the sensor behind it.
            i2c.write_u32(IC_TAR, 0x13).unwrap();
            i2c.write_u32(IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP)
                .unwrap();
            assert_eq!(
                i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_ABRT,
                0,
                "channel {ch} is enabled, so 0x13 must ACK"
            );
            assert_eq!(
                i2c.read_u32(IC_DATA_CMD).unwrap() & 0xFF,
                (0xA0 + ch) as u32,
                "channel {ch} must be answered by its own sensor"
            );
        }
    }

    #[test]
    fn comp_type_is_designware_magic() {
        let i2c = Rp2040I2c::new();
        assert_eq!(i2c.read_u32(IC_COMP_TYPE).unwrap(), IC_COMP_TYPE_MAGIC);
    }

    #[test]
    fn disabled_controller_does_not_abort() {
        let mut i2c = Rp2040I2c::new();
        i2c.write_u32(IC_DATA_CMD, 0xDE).unwrap();
        assert_eq!(i2c.read_u32(IC_RAW_INTR_STAT).unwrap() & INTR_TX_ABRT, 0);
    }
}

#[path = "i2c_net.rs"]
mod net;
