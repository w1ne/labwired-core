// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! RP2040 SPI — ARM PrimeCell PL022 SSP (datasheet §4.4, SPI0 base
//! `0x4003c000`).
//!
//! A minimal but real SSP transfer engine: the data register (`SSPDR`) feeds a
//! transmit path and a receive FIFO, and the status register (`SSPSR`) reports
//! FIFO state. With the controller enabled (`SSPCR1.SSE`) and internal loopback
//! selected (`SSPCR1.LBM`) — the PL022's built-in self-test mode — each byte
//! written to `SSPDR` is clocked straight back into the receive FIFO, so a
//! write-then-read pair returns the same byte: a genuine modelled transfer, not
//! storage. Transfers complete within the write, so `SSPSR.BSY` is never
//! observed busy and the TX FIFO always reads empty.
//!
//! Without loopback (and with no attached slave in the chip model) a written
//! byte still clocks a byte into the receive FIFO: SPI is full-duplex at the
//! physical layer, so every SCLK edge that shifts a TX bit out also shifts an
//! RX bit in from whatever MISO happens to be doing, wired or floating. The
//! value is undefined with nothing driving the line (modelled as the idle
//! level `0x00`, matching the STM32 PL022-family SPI model's precedent — see
//! `crates/core/src/peripherals/spi.rs`), but the *event* — RNE going high,
//! the RX FIFO gaining an entry — always happens. Pico-sdk's
//! `spi_write_read_blocking` (which is what Arduino's `SPI.transfer()` rides)
//! waits for `rx_remaining` to reach 0 one `spi_is_readable()` poll at a
//! time; if the model never produced RX data for an unconnected bus, that
//! wait never ends and any sketch calling `SPI.transfer()` hangs forever —
//! not a halt, an infinite spin, which is worse: it never surfaces as an
//! error at all.
//!
//! The receive FIFO is read-to-drain, so it lives behind a `RefCell`: the bus
//! read path is `&self`, but reading `SSPDR` must pop an entry.

use crate::peripherals::pad_lines::PadLines;
use crate::peripherals::spi::SpiDevice;
use crate::peripherals::spi_waveform::{SpiFraming, SpiNarrator};
use crate::{CycleClock, Peripheral, PeripheralTickResult, SimResult};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

// PL022 register offsets (RP2040 SVD, peripheral SPI0 @ 0x4003c000; identical
// in pico-sdk hardware/regs/spi.h).
const SSPCR0: u64 = 0x000;
const SSPCR1: u64 = 0x004;
const SSPDR: u64 = 0x008;
const SSPSR: u64 = 0x00c;
const SSPCPSR: u64 = 0x010;

// SSPCR0 fields (SVD bitRanges: SCR [15:8], SPH [7:7], SPO [6:6], FRF [5:4],
// DSS [3:0]). Writable mask is the SVD's SPI_SSPCR0_BITS == 0xFFFF.
const CR0_MASK: u32 = 0xFFFF;
const CR0_DSS: u32 = 0x000F;
const CR0_SPO: u32 = 1 << 6;
const CR0_SPH: u32 = 1 << 7;
const CR0_SCR_SHIFT: u32 = 8;
const CR0_SCR_MASK: u32 = 0xFF;

// SSPCR1 control bits.
const CR1_LBM: u32 = 1 << 0; // loopback mode
const CR1_SSE: u32 = 1 << 1; // synchronous serial port enable

// SSPCPSR: CPSDVSR [7:0].
const CPSR_MASK: u32 = 0x00FF;

// SSPSR status bits.
const SR_TFE: u32 = 1 << 0; // transmit FIFO empty
const SR_TNF: u32 = 1 << 1; // transmit FIFO not full
const SR_RNE: u32 = 1 << 2; // receive FIFO not empty
const SR_RFF: u32 = 1 << 3; // receive FIFO full
const SR_BSY: u32 = 1 << 4; // busy

// PL022 FIFOs are 8 entries deep.
const FIFO_DEPTH: usize = 8;

/// The pad lines this controller drives, in the order a lab probes them.
pub(crate) const SPI_LINES: &[&str] = &["SCK", "MOSI", "CSn"];
pub(crate) const LINE_SCK: usize = 0;
pub(crate) const LINE_MOSI: usize = 1;
pub(crate) const LINE_CSN: usize = 2;
/// Every line of the wire: the three above plus RX (`SSPRXD`), the one this
/// controller only reads. It is MISO for a master and MOSI for a slave. It
/// moves only when something drives it: a selected attached device, or the
/// chip at the other end of a world `gpio_net` (`spi_net`).
pub(crate) const SPI_NET_LINES: &[&str] = &["SCK", "MOSI", "CSn", "RX"];
pub(crate) const LINE_RX: usize = 3;

/// One word crossing the wire. The device exchange happens at the `SSPDR`
/// write; everything firmware or a probe can see of it happens at these cycles.
struct WireWord {
    mosi: u16,
    /// What a selected device answered; `None` when nothing drove MISO.
    miso: Option<u16>,
    /// The received word, until it enters the RX FIFO at `ready`.
    rx: Option<u16>,
    framing: SpiFraming,
    bit_time: u64,
    start: u64,
    /// Last bit captured.
    ready: u64,
    /// Frame slot over: chip select released, the next word may start.
    end: u64,
}

pub struct Rp2040Spi {
    cr0: u32,
    cr1: u32,
    cpsr: u32,
    rx_fifo: RefCell<VecDeque<u16>>,
    /// SPI slaves (MAX31855, displays, …) attached via system external_devices.
    pub attached_devices: Vec<Box<dyn SpiDevice>>,
    /// Per attached device: `Some(true)` while its GPIO `cs_pin` is driven
    /// low, `Some(false)` while driven high, `None` when the label does not
    /// resolve to a GPIO output (the device stays pass-through). Firmware
    /// drives CSn as a plain SIO GPIO (`digitalWrite`), so this is the only
    /// place a frame can end — see `sync_gpio_chip_selects`.
    gpio_cs: Vec<Option<bool>>,
    /// Wire levels published to FUNCSEL-routed SCK/MOSI/CSn pads, so a logic
    /// analyzer clipped to this bus measures a waveform instead of the SIO
    /// output latch. `None` — the common case, no lab routed the pads — costs
    /// one branch per transfer and publishes nothing.
    lines: Option<Arc<PadLines>>,
    /// Words written to `SSPDR` that are still on, or waiting for, the wire.
    wire: RefCell<VecDeque<WireWord>>,
    /// Bus cycle clock, attached by the registration choke (`add_peripheral` /
    /// `push_peripheral`). `None` (hand-built test buses): no time axis, so a
    /// word completes inside the `SSPDR` write.
    clock: Option<CycleClock>,
    /// Monotonic token so a stale in-flight wakeup from a superseded arm is
    /// ignored.
    arm_seq: u32,
    /// True while a flush wakeup is in flight, so a burst of writes arms
    /// exactly one chain rather than one per write.
    scheduled: bool,
    /// The bit-level engine used on a world `gpio_net` (see `spi_net`).
    net: net::Pl022Net,
}

impl std::fmt::Debug for Rp2040Spi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rp2040Spi")
            .field("cr0", &self.cr0)
            .field("cr1", &self.cr1)
            .field("cpsr", &self.cpsr)
            .field("wire_words", &self.wire.borrow().len())
            .finish()
    }
}

impl Default for Rp2040Spi {
    fn default() -> Self {
        Self::new()
    }
}

impl Rp2040Spi {
    pub fn new() -> Self {
        Self {
            cr0: 0,
            cr1: 0,
            cpsr: 0,
            rx_fifo: RefCell::new(VecDeque::new()),
            attached_devices: Vec::new(),
            gpio_cs: Vec::new(),
            lines: None,
            wire: RefCell::new(VecDeque::new()),
            clock: None,
            arm_seq: 0,
            scheduled: false,
            net: net::Pl022Net::default(),
        }
    }

    pub fn push_device(&mut self, device: Box<dyn SpiDevice>) {
        self.attached_devices.push(device);
    }

    fn enabled(&self) -> bool {
        self.cr1 & CR1_SSE != 0
    }

    fn loopback(&self) -> bool {
        self.cr1 & CR1_LBM != 0
    }

    fn status(&self) -> u32 {
        self.settle();
        let now = self.net_now();
        let mut sr = 0;
        let waiting = self.tx_waiting(now);
        if waiting == 0 {
            sr |= SR_TFE;
        }
        if waiting < FIFO_DEPTH {
            sr |= SR_TNF;
        }
        if !self.wire.borrow().is_empty() {
            sr |= SR_BSY;
        }
        let rx = self.rx_fifo.borrow();
        if !rx.is_empty() {
            sr |= SR_RNE;
        }
        if rx.len() >= FIFO_DEPTH {
            sr |= SR_RFF;
        }
        sr
    }

    /// Pop the head of the receive FIFO (the `SSPDR` read port).
    fn pop_dr(&self) -> u32 {
        self.settle();
        self.rx_fifo.borrow_mut().pop_front().unwrap_or(0) as u32
    }

    /// The shared pad-line cell for this controller's SCK/MOSI/CSn, created on
    /// first use at bus wiring time.
    ///
    /// SCK idles at the programmed polarity (SSPCR0.SPO, zero at reset), MOSI
    /// low, chip select RELEASED — an idle SPI bus reads CS high, and a model
    /// that idled it low would frame a transfer that never happened.
    pub(crate) fn pad_lines_arc(&mut self) -> Arc<PadLines> {
        let cpol = self.cr0 & CR0_SPO != 0;
        self.lines
            .get_or_insert_with(|| {
                let lines = PadLines::new(SPI_NET_LINES, &[cpol, false, true, false]);
                // RX is an input on every pad it reaches; on a net the other
                // lines drive nothing until the engine (`spi_net`) says so.
                lines.set_mode(LINE_RX, crate::peripherals::pad_lines::LineDrive::Input);
                for line in [LINE_SCK, LINE_MOSI, LINE_CSN] {
                    lines.set_net_idle(line, crate::peripherals::pad_lines::LineDrive::Input);
                }
                Arc::new(lines)
            })
            .clone()
    }

    /// How SSPCR0 currently frames a word on the wire.
    ///
    /// `bits` is DSS + 1. The SVD names 0000..0010 reserved, so 4 is the
    /// narrowest real frame; the clamp keeps a firmware that wrote a reserved
    /// value from producing a zero-bit frame rather than an error.
    fn framing(&self) -> SpiFraming {
        SpiFraming {
            cpol: self.cr0 & CR0_SPO != 0,
            cpha: self.cr0 & CR0_SPH != 0,
            bits: (((self.cr0 & CR0_DSS) + 1) as u8).clamp(4, 16),
        }
    }

    /// Engine cycles in one SCK period, from this controller's own timing
    /// registers.
    ///
    /// pico-sdk `hardware_spi/spi.c::spi_set_baudrate` programs
    /// `cpsr = prescale` and `SCR = postdiv - 1`, and returns
    /// `clk_peri / (prescale * postdiv)` — so one bit period is
    /// `CPSDVSR × (1 + SCR)` peripheral-clock ticks, which is what the SVD's
    /// SCR description states as `F_SSPCLK / (CPSDVSR × (1+SCR))`.
    ///
    /// Those are `clk_peri` ticks, used here as engine cycles. That is exact on
    /// the RP2040, whose `clk_peri` defaults to `clk_sys` — the same assumption
    /// `Uart::bit_time_cycles` documents for the PL011 divisors.
    ///
    /// `None` means firmware never programmed a prescaler. CPSDVSR resets to 0,
    /// which real silicon treats as an invalid divisor (the SVD requires "an
    /// even number from 2-254"), so narrating anyway would put a trace on the
    /// pad measuring a frequency the firmware never asked for. Silence beats a
    /// confident wrong answer.
    fn bit_time_cycles(&self) -> Option<u64> {
        let cpsdvsr = u64::from(self.cpsr & CPSR_MASK);
        if cpsdvsr == 0 {
            return None;
        }
        let scr = u64::from((self.cr0 >> CR0_SCR_SHIFT) & CR0_SCR_MASK);
        let ticks = cpsdvsr * (1 + scr);
        (ticks >= 2).then_some(ticks)
    }

    /// Words still in the TX FIFO: written, not yet started.
    fn tx_waiting(&self, now: u64) -> usize {
        self.wire.borrow().iter().filter(|w| w.start > now).count()
    }

    /// Put an exchanged word on the wire, after any word already there. With no
    /// clock or no programmed prescaler there is no bit time, and the word
    /// completes at once with no waveform.
    fn shift_out(&mut self, mosi: u16, miso: Option<u16>, rx: u16) {
        let (Some(clock), Some(bit_time)) = (&self.clock, self.bit_time_cycles()) else {
            Self::receive(&mut self.rx_fifo.borrow_mut(), rx);
            return;
        };
        let framing = self.framing();
        let wire = self.wire.get_mut();
        let start = wire.back().map_or(0, |w| w.end).max(clock.now());
        wire.push_back(WireWord {
            mosi,
            miso,
            rx: Some(rx),
            framing,
            bit_time,
            start,
            ready: start + bit_time / 2 + u64::from(framing.bits) * bit_time,
            end: start + framing.frame_bits() * bit_time,
        });
    }

    /// A full RX FIFO loses the word, as on silicon.
    fn receive(fifo: &mut VecDeque<u16>, word: u16) {
        if fifo.len() < FIFO_DEPTH {
            fifo.push_back(word);
        }
    }

    /// Bring the wire up to the present: received words enter the RX FIFO, and
    /// finished words are published to the pads at the cycles they occupied.
    /// Takes `&self` because firmware polls the result through register reads.
    fn settle(&self) {
        let mut wire = self.wire.borrow_mut();
        if wire.is_empty() || self.net_mode() {
            return;
        }
        let now = self.net_now();
        for word in wire.iter_mut().take_while(|w| w.ready <= now) {
            if let Some(rx) = word.rx.take() {
                Self::receive(&mut self.rx_fifo.borrow_mut(), rx);
            }
        }
        while wire.front().is_some_and(|w| w.end <= now) {
            let Some(word) = wire.pop_front() else { break };
            let followed = wire.front().is_some_and(|next| next.start == word.end);
            self.narrate(&word, followed);
        }
    }

    fn narrate(&self, word: &WireWord, followed: bool) {
        let Some(lines) = &self.lines else {
            return;
        };
        let idle = [
            lines.level(LINE_SCK),
            lines.level(LINE_MOSI),
            lines.level(LINE_CSN),
            lines.wire_level(LINE_RX),
        ];
        let mut wave =
            SpiNarrator::with_lines(LINE_SCK, LINE_MOSI, Some(LINE_CSN), &idle, word.bit_time)
                .with_miso(LINE_RX);
        wave.frame_duplex(word.mosi, word.miso, word.framing);
        if followed {
            wave.emit_held_at(lines, word.start);
        } else {
            wave.emit_starting_at(lines, word.start);
        }
    }

    /// Cycles until the last word on the wire is finished.
    fn wire_done_in(&self) -> Option<u64> {
        let end = self.wire.borrow().back()?.end;
        Some(end.saturating_sub(self.net_now()))
    }
}

impl Peripheral for Rp2040Spi {
    /// This controller hosts off-chip SPI devices, so the machine's central
    /// device-time drive fans elapsed µs out to them — the same drive, the same
    /// deltas and the same source the attached I²C slaves get. Phase A of the
    /// YAML device machine: a declarative device must not be able to tell which
    /// bus it hangs off by how much time it is told has passed.
    fn drives_central_device_time(&self) -> bool {
        true
    }

    fn gpio_chip_select_pins(&self) -> Vec<String> {
        self.attached_devices
            .iter()
            .map(|d| d.cs_pin().to_string())
            .filter(|pin| !pin.is_empty())
            .collect()
    }

    /// Re-read each device's CS pad and deliver the edges that moved:
    /// `cs_select` when it goes low, `cs_release` when it leaves low — the
    /// release is what ends a declarative device's frame.
    fn sync_gpio_chip_selects(&mut self, bus: &dyn crate::Bus) {
        self.gpio_cs.resize(self.attached_devices.len(), None);
        for (index, device) in self.attached_devices.iter_mut().enumerate() {
            let pin = device.cs_pin();
            if pin.is_empty() {
                continue;
            }
            let next = bus.read_gpio_output_by_label(pin).map(|high| !high);
            let was = self.gpio_cs[index] == Some(true);
            let now = next == Some(true);
            if now && !was {
                device.cs_select();
            } else if was && !now {
                device.cs_release();
            }
            self.gpio_cs[index] = next;
        }
    }

    fn advance_attached_device_time_us(&mut self, us: u64) {
        if us == 0 {
            return;
        }
        for dev in &mut self.attached_devices {
            dev.advance_time_us(us);
        }
    }

    /// Tier 2: collect this controller's attached devices' pin drives.
    fn drain_attached_pin_drives(&mut self, out: &mut Vec<(String, String, bool)>) {
        for dev in &mut self.attached_devices {
            crate::peripherals::device::drain_spi_pin_drives(&mut **dev, out);
        }
    }

    fn line_names(&self) -> &'static [&'static str] {
        if self.net_mode() {
            SPI_NET_LINES
        } else {
            SPI_LINES
        }
    }

    fn wire_input_edge(&mut self, line: usize, level: bool, cycle: u64) -> bool {
        self.net_edge(line, level, cycle)
    }

    fn wire_lines(&self) -> Option<&PadLines> {
        self.lines.as_deref()
    }

    // ⚠️ `needs_legacy_walk()` is DELIBERATELY not overridden here, and the
    // default (`true`) is the honest answer even though the TRANSFER is
    // write-driven.
    //
    // This model used to declare `needs_legacy_walk() -> false` with the comment
    // "pure write-driven transfer engine — tick() is the default no-op". That
    // was true while `tick()` really was the default. It is not any more: the
    // pad narration below needs a wakeup to publish on, and `tick()` is where
    // the featureless build takes it. Keeping the `false` claim alongside a
    // working `tick()` is exactly the walk-starvation bug class
    // `crate::tests::walk_starvation_contract` rule A exists to catch, and it
    // caught this — a `false` here plus whole-walk deletion means the burst is
    // never published at all.
    //
    // Returning the default costs nothing, which is the point: every consumer
    // reads the pair as `uses_scheduler() || !needs_legacy_walk()`
    // (`SystemBus::derive_walk_deletable` and the walk-differential tests), and
    // `uses_scheduler()` below is `true`, so the OR short-circuits and RP2040
    // walk-deletion lands exactly where it did before this change. Same shape as
    // `crate::peripherals::rp2040::i2c::Rp2040I2c`, which also leaves the
    // default standing and carries its delivery on the scheduler.

    /// Scheduler-driven: the burst flush rides an event chain, not the per-cycle
    /// walk.
    ///
    /// # Why an event chain and not `needs_legacy_walk() -> true`
    ///
    /// Restoring the walk would fix publication by making every RP2040 lab slow:
    /// `SystemBus::derive_walk_deletable` is all-or-nothing, so one forcing model
    /// drops the walk-deletion for the whole bus, including the majority of labs
    /// that never route an SPI pad. The chain below costs wakeups only while a
    /// word is on a routed wire, and it arms at the cycle the last one ends.
    ///
    /// `derive_walk_deletable` is `uses_scheduler() || !needs_legacy_walk()`, so
    /// this claim leaves RP2040 walk-deletion exactly where it was.
    ///
    /// Left ungated (not `cfg!(feature = "event-scheduler")`) so walk-deletion
    /// derives identically in both builds; the walk's skip of scheduler models
    /// is itself feature-gated, so a featureless build flushes through `tick()`
    /// below instead.
    fn uses_scheduler(&self) -> bool {
        true
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        if self.net_mode() {
            return self.net_take_events();
        }
        // One chain, armed only while routed pads have a waveform to come.
        // Register reads settle the wire themselves.
        if self.lines.is_none() || self.scheduled {
            return Vec::new();
        }
        let Some(delay) = self.wire_done_in() else {
            return Vec::new();
        };
        self.arm_seq = self.arm_seq.wrapping_add(1);
        self.scheduled = true;
        // `collect_scheduled_events` adds one cycle.
        vec![(delay.saturating_sub(1), self.arm_seq)]
    }

    fn on_event(
        &mut self,
        event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        if event_token == net::NET_TOKEN {
            return self.net_on_event(_sched.now());
        }
        if event_token != self.arm_seq {
            // Stale token from a superseded arm; the live chain owns publication.
            return crate::sched::EventResult::default();
        }
        self.settle();
        let next = self.wire_done_in();
        self.scheduled = next.is_some();
        crate::sched::EventResult {
            reschedule_delay: next.map(|delay| delay.max(1)),
            ..Default::default()
        }
    }

    /// Legacy-walk path only.
    ///
    /// Under `event-scheduler` the walk skips this model (`uses_scheduler`) and
    /// the chain above owns publication. Without the feature the walk still runs
    /// and this is where the burst reaches the pads. Inert — one `is_empty`
    /// check — on every bus that has not routed an SPI pad, which is every
    /// RP2040 lab that existed before this change.
    fn tick(&mut self) -> PeripheralTickResult {
        if self.net_mode() {
            self.net_tick();
            return PeripheralTickResult::default();
        }
        self.settle();
        PeripheralTickResult::default()
    }

    fn unpublished_pad_edges_from(&self) -> Option<u64> {
        self.lines.as_ref().filter(|lines| lines.watched())?;
        self.wire.borrow().front().map(|w| w.start)
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let val = match offset {
            // SSPCR0 and SSPCPSR are read-WRITE per the SVD, and pico-sdk's
            // `spi_set_baudrate` / `spi_set_format` both reach them through
            // `hw_write_masked`, i.e. a read-modify-write. A model that read
            // them as 0 silently discarded every field a RMW meant to preserve.
            SSPCR0 => self.cr0,
            SSPCR1 => self.cr1,
            SSPDR => self.pop_dr(), // reading SSPDR drains the RX FIFO
            SSPSR if self.net_mode() => self.net_status(),
            SSPSR => self.status(),
            SSPCPSR => self.cpsr,
            _ => {
                crate::census_reg!("rp2040.spi:Rp2040Spi", offset, "read");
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
            SSPCR0 => {
                self.settle();
                self.cr0 = value & CR0_MASK;
                // An idle SCK rests at SPO from this write on, not from the
                // next frame: that edge would fall inside its chip select.
                if let (Some(lines), true) = (&self.lines, self.wire.borrow().is_empty()) {
                    lines.set_line(LINE_SCK, value & CR0_SPO != 0);
                }
            }
            SSPCR1 => self.cr1 = value,
            SSPCPSR => self.cpsr = value & CPSR_MASK,
            // Full duplex: every enabled write clocks a word into the RX FIFO.
            // Loopback wires MOSI straight to MISO, so the RX word is the TX
            // word; without loopback (no attached slave in the chip model) it is
            // the undefined/idle MISO level (`0x00`) — see the module doc
            // comment for why this must still happen.
            SSPDR if self.enabled() => {
                self.settle();
                if self.tx_waiting(self.net_now()) >= FIFO_DEPTH {
                    return Ok(()); // a write to a full TX FIFO is lost
                }
                let mut driven = None;
                let word = (value & 0xffff) as u16;
                let mosi = (word & 0xFF) as u8;
                let rx_word = if self.loopback() {
                    word
                } else if !self.attached_devices.is_empty() {
                    let mut miso = 0u8;
                    for (index, dev) in self.attached_devices.iter_mut().enumerate() {
                        let selected = self.gpio_cs.get(index).copied().flatten() != Some(false);
                        if !selected && !dev.clocks_when_deselected() {
                            continue;
                        }
                        let resp = dev.transfer(mosi);
                        if selected {
                            if resp != 0 {
                                miso = resp;
                            }
                            driven = Some(u16::from(miso));
                        }
                    }
                    u16::from(miso)
                } else {
                    0
                };
                self.shift_out(word, driven, rx_word);
            }
            _ => {
                crate::census_reg!("rp2040.spi:Rp2040Spi", offset, "write");
            }
        }
        Ok(())
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        // Reading the data register (any byte lane of it) drains one FIFO entry.
        if (offset & !0x3) == SSPDR {
            let word = self.pop_dr();
            return Ok((word >> ((offset & 0x3) * 8)) as u8);
        }
        let word = self.read_u32(offset & !0x3)?;
        Ok((word >> ((offset & 0x3) * 8)) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let aligned = offset & !0x3;
        let shift = (offset & 0x3) * 8;
        // Avoid the read-modify-write going through the draining SSPDR read.
        let cur = if aligned == SSPDR {
            0
        } else {
            self.read_u32(aligned)?
        };
        let new = (cur & !(0xFF << shift)) | ((value as u32) << shift);
        self.write_u32(aligned, new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enable_loopback(spi: &mut Rp2040Spi) {
        spi.write_u32(SSPCR1, CR1_SSE | CR1_LBM).unwrap();
    }

    #[test]
    fn loopback_roundtrips_byte() {
        let mut spi = Rp2040Spi::new();
        enable_loopback(&mut spi);
        spi.write_u32(SSPDR, 0xA5).unwrap();
        // RNE must be set after the loopback transfer.
        assert_ne!(spi.read_u32(SSPSR).unwrap() & SR_RNE, 0);
        // Draining read returns the same byte.
        let rx = spi.read_u32(SSPDR).unwrap();
        assert_eq!(rx, 0xA5);
        // FIFO drained → RNE clear.
        assert_eq!(spi.read_u32(SSPSR).unwrap() & SR_RNE, 0);
    }

    #[test]
    fn non_loopback_transfer_still_completes() {
        // Full duplex: SPI.transfer()'s pico-sdk backend (spi_write_read_blocking)
        // waits for an RX byte per TX byte regardless of whether a slave is
        // wired. Without this, any real (non-loopback) SPI.transfer() sketch
        // hangs forever polling `spi_is_readable()`.
        let mut spi = Rp2040Spi::new();
        spi.write_u32(SSPCR1, CR1_SSE).unwrap(); // enabled, no loopback
        spi.write_u32(SSPDR, 0x5A).unwrap();
        assert_ne!(
            spi.read_u32(SSPSR).unwrap() & SR_RNE,
            0,
            "RNE must set on every enabled transfer, slave or no slave"
        );
        // The undefined/floating-MISO byte reads as the idle level.
        assert_eq!(spi.read_u32(SSPDR).unwrap(), 0);
    }

    #[test]
    fn disabled_port_does_not_capture() {
        let mut spi = Rp2040Spi::new();
        // Loopback selected but SSE not set → no transfer.
        spi.write_u32(SSPCR1, CR1_LBM).unwrap();
        spi.write_u32(SSPDR, 0x42).unwrap();
        assert_eq!(spi.read_u32(SSPSR).unwrap() & SR_RNE, 0);
    }

    #[test]
    fn status_reports_tx_empty_and_not_busy() {
        let spi = Rp2040Spi::new();
        let sr = spi.read_u32(SSPSR).unwrap();
        assert_ne!(sr & SR_TFE, 0, "TX FIFO empty at reset");
        assert_ne!(sr & SR_TNF, 0, "TX FIFO not full at reset");
        assert_eq!(sr & SR_BSY, 0, "not busy at reset");
    }

    #[test]
    fn control_registers_read_back_what_a_read_modify_write_left() {
        // pico-sdk reaches SSPCR0 only through `hw_write_masked`, which reads
        // the register, merges its field and writes back. While SSPCR0 read as
        // zero, `spi_set_format`'s DSS/SPO/SPH write silently erased the SCR
        // `spi_set_baudrate` had just programmed, and vice versa.
        let mut spi = Rp2040Spi::new();
        spi.write_u32(SSPCPSR, 2).unwrap();
        spi.write_u32(SSPCR0, 62 << CR0_SCR_SHIFT).unwrap();
        // The format write is a RMW: read, merge DSS/SPO/SPH, write back.
        let merged = (spi.read_u32(SSPCR0).unwrap() & !(CR0_DSS | CR0_SPO | CR0_SPH)) | 0x07;
        spi.write_u32(SSPCR0, merged).unwrap();
        assert_eq!(spi.read_u32(SSPCPSR).unwrap(), 2);
        assert_eq!(
            (spi.read_u32(SSPCR0).unwrap() >> CR0_SCR_SHIFT) & CR0_SCR_MASK,
            62,
            "the format write must not erase the baud rate",
        );
        assert_eq!(spi.framing().bits, 8, "DSS 0b0111 is an 8-bit frame");
    }

    #[test]
    fn the_bit_period_is_the_prescaler_times_one_plus_scr() {
        // pico-sdk spi_set_baudrate: baud = clk_peri / (CPSDVSR * (1 + SCR)).
        // For 1 MHz from a 125 MHz clk_peri it programs CPSDVSR=2, SCR=62.
        let mut spi = Rp2040Spi::new();
        assert_eq!(
            spi.bit_time_cycles(),
            None,
            "CPSDVSR resets to 0, an invalid divisor — no timebase, no waveform",
        );
        spi.write_u32(SSPCPSR, 2).unwrap();
        spi.write_u32(SSPCR0, 62 << CR0_SCR_SHIFT).unwrap();
        assert_eq!(spi.bit_time_cycles(), Some(126));
        // Dropping the (1 + SCR) factor would give 2 here.
        spi.write_u32(SSPCR0, 0).unwrap();
        assert_eq!(spi.bit_time_cycles(), Some(2), "SCR = 0 is a divide by 1");
    }

    #[test]
    fn a_controller_with_no_routed_pads_buffers_nothing() {
        // The zero-cost claim: every RP2040 lab that predates pad routing must
        // allocate nothing and arm no wakeup.
        let mut spi = Rp2040Spi::new();
        spi.write_u32(SSPCPSR, 2).unwrap();
        spi.write_u32(SSPCR1, CR1_SSE).unwrap();
        for byte in 0..64u32 {
            spi.write_u32(SSPDR, byte).unwrap();
        }
        assert!(spi.wire.borrow().is_empty());
        assert!(spi.take_scheduled_events().is_empty());
    }

    #[test]
    fn a_word_is_busy_then_received_then_published_at_its_wire_time() {
        let clock = CycleClock::default();
        let mut spi = Rp2040Spi::new();
        spi.attach_cycle_clock(clock.clone());
        let lines = spi.pad_lines_arc();
        lines.merge_tap(Some(Default::default()), &[], &[vec![0]]);
        spi.write_u32(SSPCPSR, 2).unwrap();
        spi.write_u32(SSPCR0, (62 << CR0_SCR_SHIFT) | 0x07).unwrap();
        spi.write_u32(SSPCR1, CR1_SSE | CR1_LBM).unwrap();

        clock.publish(1_000_000);
        spi.write_u32(SSPDR, 0xA5).unwrap();
        let sr = |spi: &Rp2040Spi| spi.read_u32(SSPSR).unwrap() & (SR_BSY | SR_RNE);
        assert_eq!(sr(&spi), SR_BSY, "still shifting, nothing received");
        // Half a period of setup and 8 bits of 126 cycles.
        clock.publish(1_000_000 + 63 + 8 * 126);
        assert_eq!(sr(&spi), SR_BSY | SR_RNE);
        assert_eq!(spi.unpublished_pad_edges_from(), Some(1_000_000));
        clock.publish(1_000_000 + 1_260);
        assert_eq!(sr(&spi), SR_RNE);
        assert_eq!(spi.unpublished_pad_edges_from(), None);
        assert!(lines.level(LINE_MOSI), "0xA5 ends on a one");
        assert_eq!(spi.read_u32(SSPDR).unwrap(), 0xA5);
    }
}

#[path = "spi_net.rs"]
mod net;
