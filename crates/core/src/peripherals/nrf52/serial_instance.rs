// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! nRF52 Serial Instance — SPIM0/TWIM0 at a shared base address.
//!
//! On real nRF52840 silicon the single 4 KB window at 0x40003000 hosts
//! SPIM0, SPIS0, SPI0, TWIM0, TWI0 and TWIS0; the active sub-peripheral
//! is selected by ENABLE (offset 0x500):
//!
//!   ENABLE = 2 → SPIS (SPI slave with EasyDMA)
//!   ENABLE = 5 → TWI  (I²C master, byte registers; inside the TWIM model)
//!   ENABLE = 6 → TWIM (I²C master with EasyDMA)
//!   ENABLE = 7 → SPIM (SPI master with EasyDMA)
//!   ENABLE = 9 → TWIS (I²C slave with EasyDMA)
//!
//! This struct wraps [`Spi`] (Nrf52Spim layout), [`Nrf52Twim`],
//! [`Nrf52Spis`] and [`Nrf52Twis`] behind the same [`Peripheral`] surface.
//! Reads/writes to offset 0x500 update a shared enable field and are
//! forwarded to every sub-peripheral so their internal enable state stays
//! coherent. All other offsets are dispatched to the sub-peripheral
//! selected by the current enable value.

use crate::peripherals::i2c::I2cDevice;
use crate::peripherals::nrf52::spis::Nrf52Spis;
use crate::peripherals::nrf52::twim::Nrf52Twim;
use crate::peripherals::nrf52::twis::Nrf52Twis;
use crate::peripherals::spi::{Spi, SpiDevice, SpiRegisterLayout};
use crate::{Bus, Peripheral, PeripheralTickResult, SimResult};

const OFF_ENABLE: u64 = 0x500;
const ENABLE_TWIM: u32 = 6;
/// The TWI master (byte registers), a personality of the TWIM model.
const ENABLE_TWI: u32 = crate::peripherals::nrf52::twim::twi::ENABLE_TWI;
const ENABLE_SPIM: u32 = 7;
const ENABLE_SPIS: u32 = crate::peripherals::nrf52::spis::ENABLE_SPIS;
const ENABLE_TWIS: u32 = crate::peripherals::nrf52::twis::ENABLE_TWIS;
const ENABLE_MASK: u32 = 0xF;
/// The PSEL block: 0x508 and 0x50C are TWIM's SCL/SDA and SPIM's SCK/MOSI —
/// the SAME two words on silicon — and 0x510/0x514 continue it (SPIM MISO,
/// SPIM CSN). One register file, personality-selected: nRF52840 PS v1.11
/// §6.31.7 (TWIM, p791) against §6.25.6 (SPIM, p727).
const OFF_PSEL_FIRST: u64 = 0x508;
const OFF_PSEL_LAST: u64 = 0x514;
/// `SHORTS`, the first register past the task and event blocks.
const OFF_CONFIG_FIRST: u64 = 0x200;

/// Unified SPIM0/TWIM0 serial instance at a single MMIO base.
///
/// Holds both sub-peripheral models live; the active one is determined by
/// the ENABLE register at offset 0x500.  Sub-peripheral state is always
/// up-to-date regardless of which is enabled.
#[derive(Debug)]
pub struct Nrf52SerialInstance {
    spim: Spi,
    twim: Nrf52Twim,
    spis: Nrf52Spis,
    twis: Nrf52Twis,
    enable: u32,
}

impl Nrf52SerialInstance {
    pub fn new() -> Self {
        Self {
            spim: Spi::new_with_layout(SpiRegisterLayout::Nrf52Spim),
            twim: Nrf52Twim::new(),
            spis: Nrf52Spis::new(),
            twis: Nrf52Twis::new(),
            enable: 0,
        }
    }

    /// Attach an I²C slave. `dev` is expected to already be trace-wrapped by the
    /// caller (the nRF52 factory wraps via `bus_trace::wrap_i2c`); this only
    /// forwards to the TWIM's raw push.
    pub fn attach_i2c(&mut self, dev: Box<dyn I2cDevice>) {
        self.twim.push_slave(dev);
    }

    /// Attach a SPI device (already trace-wrapped by the caller); forwards to the
    /// SPIM's raw push.
    pub fn attach_spi(&mut self, dev: Box<dyn SpiDevice>) {
        self.spim.push_device(dev);
    }

    /// The TWIM sub-peripheral's attached I²C slaves, in attach order.
    pub fn attached_i2c_devices(&self) -> &[std::cell::RefCell<Box<dyn I2cDevice>>] {
        self.twim.attached_devices()
    }

    /// The SPIM sub-peripheral's attached SPI devices, in attach order.
    pub fn attached_spi_devices_mut(&mut self) -> &mut [Box<dyn SpiDevice>] {
        &mut self.spim.attached_devices
    }

    /// The TWIM half's SCL/SDA pad-line cell (bus wiring time only).
    pub(crate) fn twim_pad_lines_arc(
        &mut self,
    ) -> std::sync::Arc<crate::peripherals::pad_lines::PadLines> {
        self.twim.pad_lines_arc()
    }

    /// The SPIM half's SCK/MOSI/MISO pad-line cell (bus wiring time only).
    pub(crate) fn spim_pad_lines_arc(
        &mut self,
    ) -> std::sync::Arc<crate::peripherals::pad_lines::PadLines> {
        self.spim.line_levels_arc().pad_lines().clone()
    }

    /// Give the TWIM half its pin claims. Its `sync_pin_claims` gates on
    /// `ENABLE == 6`, so the two halves of this window can never both hold the
    /// same pad.
    pub(crate) fn install_twim_pin_claims(
        &mut self,
        claims: &std::sync::Arc<crate::peripherals::nrf52::pin_select::NrfPinClaims>,
        scl_token: u32,
        sda_token: u32,
    ) {
        self.twim.install_pin_claims(claims, scl_token, sda_token);
    }

    /// Give the SPIM half its pin claims; gated on `ENABLE == 7`.
    pub(crate) fn install_spim_pin_claims(
        &mut self,
        claims: &std::sync::Arc<crate::peripherals::nrf52::pin_select::NrfPinClaims>,
        sck_token: u32,
        mosi_token: u32,
        miso_token: u32,
    ) {
        self.spim
            .install_nrf_pin_claims(claims, sck_token, mosi_token, miso_token);
    }

    /// The SPIS half's SCK/MOSI/MISO/CSN pad-line cell (bus wiring time).
    pub(crate) fn spis_pad_lines_arc(
        &mut self,
    ) -> std::sync::Arc<crate::peripherals::pad_lines::PadLines> {
        self.spis.pad_lines_arc()
    }

    /// Give the SPIS half its pin claims (tokens in SCK, MOSI, MISO, CSN
    /// order); gated on `ENABLE == 2`.
    pub(crate) fn install_spis_pin_claims(
        &mut self,
        claims: &std::sync::Arc<crate::peripherals::nrf52::pin_select::NrfPinClaims>,
        tokens: [u32; 4],
    ) {
        self.spis.install_pin_claims(claims, tokens);
    }

    /// The TWIS half's SCL/SDA pad-line cell (bus wiring time).
    pub(crate) fn twis_pad_lines_arc(
        &mut self,
    ) -> std::sync::Arc<crate::peripherals::pad_lines::PadLines> {
        self.twis.pad_lines_arc()
    }

    /// Give the TWIS half its pin claims; gated on `ENABLE == 9`.
    pub(crate) fn install_twis_pin_claims(
        &mut self,
        claims: &std::sync::Arc<crate::peripherals::nrf52::pin_select::NrfPinClaims>,
        scl_token: u32,
        sda_token: u32,
    ) {
        self.twis.install_pin_claims(claims, scl_token, sda_token);
    }

    fn active(&self) -> u32 {
        self.enable & ENABLE_MASK
    }

    /// The slave personalities, which have no attached-device side.
    fn slave(&self) -> Option<&dyn Peripheral> {
        match self.active() {
            ENABLE_SPIS => Some(&self.spis),
            ENABLE_TWIS => Some(&self.twis),
            _ => None,
        }
    }

    fn slave_mut(&mut self) -> Option<&mut dyn Peripheral> {
        match self.active() {
            ENABLE_SPIS => Some(&mut self.spis),
            ENABLE_TWIS => Some(&mut self.twis),
            _ => None,
        }
    }

    /// Write the shared `ENABLE` (or a PSEL word, one register file on
    /// silicon) to every personality.
    fn broadcast_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.twim.write_u32(offset, value)?;
        self.spim.write_u32(offset, value)?;
        self.spis.write_u32(offset, value)?;
        self.twis.write_u32(offset, value)
    }
}

impl Default for Nrf52SerialInstance {
    fn default() -> Self {
        Self::new()
    }
}

impl Peripheral for Nrf52SerialInstance {
    /// A SERIAL instance is ONE bus peripheral wrapping TWO controllers (SPIM +
    /// TWIM), and the machine only sees the wrapper. If this did not forward,
    /// the sub-controllers' own opt-ins would never be consulted and every
    /// device on an nRF52 would be frozen in time — the exact shape of bug
    /// `as_any_mut` defaulting to `None` produced elsewhere in this engine.
    fn drives_central_device_time(&self) -> bool {
        true
    }

    fn advance_attached_device_time_us(&mut self, us: u64) {
        if us == 0 {
            return;
        }
        for cell in self.twim.attached_devices() {
            cell.borrow_mut().advance_time_us(us);
        }
        for dev in &mut self.spim.attached_devices {
            dev.advance_time_us(us);
        }
    }

    /// Tier 2: collect this controller's attached devices' pin drives.
    fn drain_attached_pin_drives(&mut self, out: &mut Vec<(String, String, bool)>) {
        for cell in self.twim.attached_devices() {
            crate::peripherals::device::drain_i2c_pin_drives(&mut **cell.borrow_mut(), out);
        }
        for dev in &mut self.spim.attached_devices {
            crate::peripherals::device::drain_spi_pin_drives(&mut **dev, out);
        }
    }

    /// ONE MMIO window, two personalities, two independent wires — so the
    /// probeable line names are the ones `ENABLE` has actually selected.
    ///
    /// A window with `ENABLE` still at 0 publishes NO names, which is the
    /// honest answer: nothing is driving these pads yet, and answering `SCL`
    /// there would arm a probe on a wire the firmware may go on to configure
    /// as SPI. Arm the probe after the driver has enabled the peripheral, the
    /// same order a lab bench needs.
    fn line_names(&self) -> &'static [&'static str] {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => crate::peripherals::nrf52::twim::TWIM_LINES,
            ENABLE_SPIM => self.spim.line_names(),
            ENABLE_SPIS | ENABLE_TWIS => self.slave().map_or(&[], |s| s.line_names()),
            _ => &[],
        }
    }

    fn wire_lines(&self) -> Option<&crate::peripherals::pad_lines::PadLines> {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.wire_lines(),
            ENABLE_SPIM => self.spim.wire_lines(),
            _ => self.slave().and_then(|s| s.wire_lines()),
        }
    }

    fn wire_input_edge(&mut self, line: usize, level: bool, cycle: u64) -> bool {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.wire_input_edge(line, level, cycle),
            ENABLE_SPIM => self.spim.wire_input_edge(line, level, cycle),
            _ => self
                .slave_mut()
                .is_some_and(|s| s.wire_input_edge(line, level, cycle)),
        }
    }

    /// Every personality keeps its own wire engine on the one clock.
    fn attach_cycle_clock(&mut self, clock: crate::CycleClock) {
        self.twim.attach_cycle_clock(clock.clone());
        self.spim.attach_cycle_clock(clock.clone());
        self.spis.attach_cycle_clock(clock.clone());
        self.twis.attach_cycle_clock(clock);
    }

    fn claims_pads(&self) -> bool {
        true
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        if offset & !3 == OFF_ENABLE {
            let byte_shift = (offset % 4) * 8;
            return Ok(((self.enable & ENABLE_MASK) >> byte_shift) as u8);
        }
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.read(offset),
            ENABLE_SPIM => self.spim.read(offset),
            ENABLE_SPIS => self.spis.read(offset),
            ENABLE_TWIS => self.twis.read(offset),
            // ENABLE=0: pinctrl writes PSEL before ENABLE is set; shadow to TWIM.
            _ => self.twim.read(offset),
        }
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if offset & !3 == OFF_ENABLE {
            // Reconstruct a 32-bit RMW before forwarding.
            let byte_shift = (offset % 4) * 8;
            let mask: u32 = 0xFF << byte_shift;
            let new32 = (self.enable & !mask) | ((value as u32) << byte_shift);
            self.enable = new32 & ENABLE_MASK;
            return self.broadcast_u32(OFF_ENABLE, self.enable);
        }
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.write(offset, value),
            ENABLE_SPIM => self.spim.write(offset, value),
            ENABLE_SPIS => self.spis.write(offset, value),
            ENABLE_TWIS => self.twis.write(offset, value),
            // ENABLE=0: pinctrl writes PSEL before ENABLE is set; shadow to TWIM.
            _ => self.twim.write(offset, value),
        }
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        if offset == OFF_ENABLE {
            return Ok(self.enable & ENABLE_MASK);
        }
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.read_u32(offset),
            ENABLE_SPIM => self.spim.read_u32(offset),
            ENABLE_SPIS => self.spis.read_u32(offset),
            ENABLE_TWIS => self.twis.read_u32(offset),
            // ENABLE=0: pinctrl writes PSEL before ENABLE is set; shadow to TWIM
            // — EXCEPT across the PSEL block, which must mirror the write path
            // below. Writes there go to BOTH halves, so both hold the same
            // words; but TWIM only models 0x508/0x50C (SCL/SDA), so reading
            // SPIM's MISO (0x510) or CSN (0x514) off the TWIM half returned 0
            // while silicon — one register file, personality-selected — returns
            // what was written. Read the SPIM half, which spans all four.
            //
            // Found by the live nRF52840 MMIO diff on 2026-08-09: PSEL.SCK and
            // PSEL.MOSI matched, PSEL.MISO read sim=0x0 vs hw=0x2E. The write
            // path had already been widened to the whole block; the read path
            // was not given the same treatment.
            _ if (OFF_PSEL_FIRST..=OFF_PSEL_LAST).contains(&offset) => self.spim.read_u32(offset),
            _ => self.twim.read_u32(offset),
        }
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if offset == OFF_ENABLE {
            self.enable = value & ENABLE_MASK;
            // Keep every sub-peripheral's internal enable coherent.
            return self.broadcast_u32(offset, value);
        }
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.write_u32(offset, value),
            ENABLE_SPIM => self.spim.write_u32(offset, value),
            ENABLE_SPIS => self.spis.write_u32(offset, value),
            ENABLE_TWIS => self.twis.write_u32(offset, value),
            // ENABLE=0: pinctrl writes PSEL before ENABLE is set; shadow to
            // TWIM — and, for the PSEL block ONLY, to SPIM as well.
            //
            // On silicon there is one register file behind this window and
            // ENABLE selects a personality, so 0x508/0x50C ARE the same two
            // words whether you call them PSEL.SCL/SDA or PSEL.SCK/MOSI. The
            // TWIM-only shadow was enough while the values were merely read
            // back, but they now ROUTE: nrfx and Zephyr pinctrl both program
            // PSEL while the instance is disabled and set ENABLE afterwards, so
            // a SPIM0 whose PSEL never reached the SPIM half would enable onto
            // two Disconnected pins and its waveform would reach no pad at all —
            // silently, with every register read still correct.
            //
            // The same holds past the PSEL block: SHORTS, INTEN, the EasyDMA
            // descriptors, FREQUENCY/CONFIG/ORC are words of the one register
            // file, and firmware may well program them before ENABLE (a SPIM
            // whose TXD.MAXCNT stayed 0 because it was written while the
            // window was disabled clocked nothing). Tasks and events stay
            // with TWIM: a task written to a disabled window starts nothing.
            _ if offset >= OFF_CONFIG_FIRST => self.broadcast_u32(offset, value),
            _ => self.twim.write_u32(offset, value),
        }
    }

    fn read_u16(&self, offset: u64) -> SimResult<u16> {
        if offset & !3 == OFF_ENABLE {
            return Ok((self.enable & ENABLE_MASK) as u16);
        }
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.read_u16(offset),
            ENABLE_SPIM => self.spim.read_u16(offset),
            ENABLE_SPIS => self.spis.read_u16(offset),
            ENABLE_TWIS => self.twis.read_u16(offset),
            _ => self.twim.read_u16(offset),
        }
    }

    fn write_u16(&mut self, offset: u64, value: u16) -> SimResult<()> {
        if offset & !3 == OFF_ENABLE {
            self.enable = (value as u32) & ENABLE_MASK;
            return self.broadcast_u32(OFF_ENABLE, self.enable);
        }
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.write_u16(offset, value),
            ENABLE_SPIM => self.spim.write_u16(offset, value),
            ENABLE_SPIS => self.spis.write_u16(offset, value),
            ENABLE_TWIS => self.twis.write_u16(offset, value),
            _ => self.twim.write_u16(offset, value),
        }
    }

    fn tick(&mut self) -> PeripheralTickResult {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => {
                self.spim.poll_external_bus_devices();
                self.twim.tick()
            }
            ENABLE_SPIM => self.spim.tick(),
            ENABLE_SPIS => {
                self.spim.poll_external_bus_devices();
                self.spis.tick()
            }
            ENABLE_TWIS => {
                self.spim.poll_external_bus_devices();
                self.twis.tick()
            }
            _ => {
                self.spim.poll_external_bus_devices();
                PeripheralTickResult::default()
            }
        }
    }

    fn needs_bus_tick(&self) -> bool {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => {
                self.twim.needs_bus_tick() || self.spim.has_external_bus_device()
            }
            ENABLE_SPIM => self.spim.needs_bus_tick(),
            ENABLE_SPIS | ENABLE_TWIS => {
                self.slave().is_some_and(|s| s.needs_bus_tick())
                    || self.spim.has_external_bus_device()
            }
            _ => self.spim.has_external_bus_device(),
        }
    }

    fn tick_with_bus(&mut self, bus: &mut dyn Bus) {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => {
                self.spim.poll_external_bus_devices();
                self.twim.tick_with_bus(bus);
            }
            ENABLE_SPIM => self.spim.tick_with_bus(bus),
            ENABLE_SPIS => {
                self.spim.poll_external_bus_devices();
                self.spis.tick_with_bus(bus);
            }
            ENABLE_TWIS => {
                self.spim.poll_external_bus_devices();
                self.twis.tick_with_bus(bus);
            }
            _ => self.spim.poll_external_bus_devices(),
        }
    }

    fn on_event(
        &mut self,
        event_token: u32,
        sched: &mut crate::sched::EventScheduler,
        bus: &mut dyn Bus,
    ) -> crate::sched::EventResult {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.on_event(event_token, sched, bus),
            ENABLE_SPIM => self.spim.on_event(event_token, sched, bus),
            ENABLE_SPIS => self.spis.on_event(event_token, sched, bus),
            ENABLE_TWIS => self.twis.on_event(event_token, sched, bus),
            _ => crate::sched::EventResult::default(),
        }
    }

    fn uses_scheduler(&self) -> bool {
        // Both sub-peripherals are scheduler-driven; when neither is enabled
        // the instance is a pure config surface (no walk work). Always true
        // so ENABLE flips after bus construction cannot re-introduce a
        // forcer on a walk-deleted bus.
        true
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn sync_to(&mut self, tick_now: u64) {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.sync_to(tick_now),
            ENABLE_SPIM => self.spim.sync_to(tick_now),
            _ => {}
        }
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        match self.active() {
            ENABLE_TWIM | ENABLE_TWI => self.twim.take_scheduled_events(),
            ENABLE_SPIM => self.spim.take_scheduled_events(),
            ENABLE_SPIS => self.spis.take_scheduled_events(),
            ENABLE_TWIS => self.twis.take_scheduled_events(),
            _ => Vec::new(),
        }
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    /// Forward the stimulus walk into BOTH sub-peripherals.
    ///
    /// The mux owns its devices (the nRF52 factory attaches manifest externals
    /// straight into `twim`/`spim`), so a walk that stopped at this struct
    /// would report no inputs at all for every device on the shared
    /// SPIM0/TWIM0 window — discoverable by nothing, drivable by nothing.
    /// Both sub-models are held live regardless of ENABLE, so both are walked:
    /// a sensor must stay addressable while the mux happens to be in the other
    /// mode.
    fn for_each_attached_sim_input(
        &mut self,
        f: &mut dyn FnMut(&mut dyn crate::sim_input::SimInput) -> bool,
    ) -> bool {
        self.twim.for_each_attached_sim_input(f) || self.spim.for_each_attached_sim_input(f)
    }

    /// Same reasoning as the sim-input walk above: both halves of the shared
    /// SPIM/TWIM window are held live, so both are walked regardless of ENABLE.
    fn for_each_attached_device(&self, f: &mut dyn FnMut(crate::inspect::AttachedDeviceRef<'_>)) {
        self.twim.for_each_attached_device(f);
        self.spim.for_each_attached_device(f);
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "enable": self.enable,
            "spim": self.spim.snapshot(),
            "twim": self.twim.snapshot(),
        })
    }

    fn restore(&mut self, state: serde_json::Value) -> SimResult<()> {
        if let Some(v) = state.get("enable").and_then(|v| v.as_u64()) {
            self.enable = (v as u32) & ENABLE_MASK;
        }
        if let Some(spim_state) = state.get("spim") {
            self.spim.restore(spim_state.clone())?;
        }
        if let Some(twim_state) = state.get("twim") {
            self.twim.restore(twim_state.clone())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Bus, DmaRequest, SimulationConfig};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct ExternalCanPoller(Arc<AtomicUsize>);
    impl SpiDevice for ExternalCanPoller {
        fn needs_external_bus_poll(&self) -> bool {
            true
        }
        fn component_id(&self) -> Option<&str> {
            Some("external-can")
        }
        fn poll_external_bus(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn transfer(&mut self, _mosi: u8) -> u8 {
            0
        }
        fn cs_pin(&self) -> &str {
            "P0.04"
        }
    }

    #[test]
    fn external_can_poll_is_independent_of_serial_mode() {
        for mode in [0, ENABLE_TWIM] {
            let polls = Arc::new(AtomicUsize::new(0));
            let mut serial = Nrf52SerialInstance::new();
            serial.attach_spi(Box::new(ExternalCanPoller(polls.clone())));
            write32(&mut serial, OFF_ENABLE, mode);
            serial.tick_with_bus(&mut FlatRam::new());
            assert_eq!(polls.load(Ordering::SeqCst), 1, "mode {mode} polls once");
        }
    }

    // ── Minimal flat-RAM bus ──────────────────────────────────────────────────

    struct FlatRam {
        mem: HashMap<u64, u8>,
        config: SimulationConfig,
    }

    impl FlatRam {
        fn new() -> Self {
            Self {
                mem: HashMap::new(),
                config: SimulationConfig::default(),
            }
        }

        fn write_slice(&mut self, base: u64, data: &[u8]) {
            for (i, &b) in data.iter().enumerate() {
                self.mem.insert(base + i as u64, b);
            }
        }

        fn read_slice(&self, base: u64, len: usize) -> Vec<u8> {
            (0..len)
                .map(|i| *self.mem.get(&(base + i as u64)).unwrap_or(&0))
                .collect()
        }
    }

    impl Bus for FlatRam {
        fn read_u8(&self, addr: u64) -> crate::SimResult<u8> {
            Ok(*self.mem.get(&addr).unwrap_or(&0))
        }
        fn write_u8(&mut self, addr: u64, value: u8) -> crate::SimResult<()> {
            self.mem.insert(addr, value);
            Ok(())
        }
        fn tick_peripherals(&mut self) -> Vec<u32> {
            Vec::new()
        }
        fn execute_dma(&mut self, _requests: &[DmaRequest]) -> crate::SimResult<()> {
            Ok(())
        }
        fn config(&self) -> &SimulationConfig {
            &self.config
        }
    }

    fn write32(s: &mut Nrf52SerialInstance, offset: u64, value: u32) {
        s.write_u32(offset, value).unwrap();
    }

    fn read32(s: &Nrf52SerialInstance, offset: u64) -> u32 {
        s.read_u32(offset).unwrap()
    }

    // ── ENABLE readback ───────────────────────────────────────────────────────

    #[test]
    fn enable_readback_twim() {
        let mut s = Nrf52SerialInstance::new();
        write32(&mut s, OFF_ENABLE, ENABLE_TWIM);
        assert_eq!(read32(&s, OFF_ENABLE), ENABLE_TWIM);
    }

    #[test]
    fn enable_readback_spim() {
        let mut s = Nrf52SerialInstance::new();
        write32(&mut s, OFF_ENABLE, ENABLE_SPIM);
        assert_eq!(read32(&s, OFF_ENABLE), ENABLE_SPIM);
    }

    #[test]
    fn enable_mask_4_bits() {
        let mut s = Nrf52SerialInstance::new();
        write32(&mut s, OFF_ENABLE, 0xFF);
        assert_eq!(read32(&s, OFF_ENABLE), 0xF);
    }

    // ── TWIM path: muxed BME280 chip-id read (0xD0 → 0x60) ──────────────────
    //
    // Sequence mirrors a typical nRF52 I²C register read:
    //   1. TX  [reg_addr]          — set the register pointer to 0xD0
    //   2. RX  1 byte              — read the chip-id
    //
    // The declarative BME280 (`configs/devices/bme280.yaml`) answers 0x60 at
    // 0xD0, the silicon chip id.

    #[test]
    fn twim_path_reads_bme280_chip_id() {
        let bme280 = crate::peripherals::components::GenericI2cDevice::from_yaml(
            labwired_config::embedded_device_yaml("bme280").expect("bme280 descriptor is embedded"),
            0x76,
        )
        .expect("bme280.yaml builds");
        let mut s = Nrf52SerialInstance::new();
        s.attach_i2c(Box::new(bme280));
        let mut bus = FlatRam::new();

        // TX buffer: one byte = register address 0xD0.
        let tx_base: u64 = 0x2000_0000;
        let rx_base: u64 = 0x2000_0100;
        bus.write_slice(tx_base, &[0xD0u8]);

        // Enable TWIM.
        write32(&mut s, OFF_ENABLE, ENABLE_TWIM);

        // Set I²C target address (BME280 = 0x76).
        write32(&mut s, 0x588, 0x76); // ADDRESS

        // TX descriptor: send register address byte.
        write32(&mut s, 0x544, tx_base as u32); // TXD.PTR
        write32(&mut s, 0x548, 1); // TXD.MAXCNT = 1

        // SHORT: LASTTX→STARTRX (write-then-read in one transaction).
        write32(&mut s, 0x200, 1 << 7); // SHORTS: LASTTX_STARTRX

        // RX descriptor: receive one byte.
        write32(&mut s, 0x534, rx_base as u32); // RXD.PTR
        write32(&mut s, 0x538, 1); // RXD.MAXCNT = 1

        // Fire TASKS_STARTTX.
        write32(&mut s, 0x008, 1);
        assert!(s.needs_bus_tick(), "pending TX must be set");

        // Drive the EasyDMA engine to completion. The TWIM model now imposes
        // realistic wire latency (see Nrf52Twim::transfer_cycles), so the
        // TX→RX chain spans many ticks rather than two; drain until idle.
        let mut guard = 0u32;
        while s.needs_bus_tick() {
            s.tick_with_bus(&mut bus);
            guard += 1;
            assert!(guard < 5_000_000, "muxed TWIM transfer never completed");
        }

        let chip_id = bus.read_slice(rx_base, 1);
        assert_eq!(chip_id[0], 0x60, "BME280 chip-id must be 0x60");

        // EVENTS_LASTRX must be set (nRF52840 TWIM offset 0x15C = bit-23).
        assert_eq!(read32(&s, 0x15C), 1, "EVENTS_LASTRX must be 1");
    }

    // ── SPIM path: EasyDMA loopback through the mux ───────────────────────────

    #[test]
    fn spim_path_easydma_events_end() {
        let mut s = Nrf52SerialInstance::new();
        let mut bus = FlatRam::new();

        let tx_base: u64 = 0x2000_0200;
        let rx_base: u64 = 0x2000_0300;
        bus.write_slice(tx_base, &[0xAA, 0xBB, 0xCC]);

        // Enable SPIM.
        write32(&mut s, OFF_ENABLE, ENABLE_SPIM);

        write32(&mut s, 0x544, tx_base as u32); // TXD.PTR
        write32(&mut s, 0x548, 3); // TXD.MAXCNT
        write32(&mut s, 0x534, rx_base as u32); // RXD.PTR
        write32(&mut s, 0x538, 3); // RXD.MAXCNT

        // TASKS_START (nRF52 SPIM offset 0x010).
        write32(&mut s, 0x010, 1);
        assert!(s.needs_bus_tick(), "SPIM pending after TASKS_START");

        s.tick_with_bus(&mut bus);

        // EVENTS_END must be 1.
        assert_eq!(
            read32(&s, 0x118),
            1,
            "EVENTS_END must be 1 after SPIM transfer"
        );
        assert_eq!(read32(&s, 0x120), 1, "EVENTS_ENDTX must be 1");
        assert_eq!(read32(&s, 0x110), 1, "EVENTS_ENDRX must be 1");

        // TXD.AMOUNT == 3.
        assert_eq!(read32(&s, 0x54C), 3, "TXD.AMOUNT");
        assert!(!s.needs_bus_tick(), "no pending after SPIM tick");
    }

    // ── Dispatch isolation ────────────────────────────────────────────────────
    // When TWIM is active a write to a TWIM-specific offset must not bleed
    // SPIM state (and vice versa).  Light smoke: write to TWIM ADDRESS (0x588)
    // while TWIM is active, then switch to SPIM and verify EVENTS_END is still 0.

    // ── Pre-enable PSEL shadow ────────────────────────────────────────────────
    // nrfx / Zephyr pinctrl writes PSEL.SCL and PSEL.SDA _before_ ENABLE is
    // written (they share offset space 0x508/0x50C with SPIM PSEL).  The mux
    // must shadow those writes to the TWIM model so nrfx_twim_init can read
    // them back without calling nrf_gpio_pin_present_check on 0x7FFFFFFF.

    #[test]
    fn psel_writes_before_enable_are_shadowed_to_twim() {
        let mut s = Nrf52SerialInstance::new();

        // ENABLE=0 at construction; write PSEL.SCL (P0.27) and PSEL.SDA (P0.26)
        // the way Zephyr pinctrl does before writing ENABLE.
        write32(&mut s, 0x508, 27); // PSEL.SCL
        write32(&mut s, 0x50C, 26); // PSEL.SDA

        // Now enable TWIM; the stored PSEL values must be readable.
        write32(&mut s, OFF_ENABLE, ENABLE_TWIM);
        assert_eq!(
            read32(&s, 0x508),
            27,
            "PSEL.SCL written before ENABLE must survive into TWIM mode"
        );
        assert_eq!(
            read32(&s, 0x50C),
            26,
            "PSEL.SDA written before ENABLE must survive into TWIM mode"
        );
    }

    #[test]
    fn dispatch_isolation_twim_write_does_not_set_spim_events() {
        let mut s = Nrf52SerialInstance::new();

        // Enable TWIM and poke a TWIM-specific register.
        write32(&mut s, OFF_ENABLE, ENABLE_TWIM);
        write32(&mut s, 0x588, 0x42); // ADDRESS (TWIM-only)

        // Switch to SPIM — no transfer was initiated; EVENTS_END must be 0.
        write32(&mut s, OFF_ENABLE, ENABLE_SPIM);
        assert_eq!(
            read32(&s, 0x118),
            0,
            "EVENTS_END must be 0 after TWIM-side write with no SPIM transfer"
        );
        assert!(
            !s.needs_bus_tick(),
            "no pending bus tick on SPIM when no transfer started"
        );
    }

    /// Regression: the whole PSEL block must read back what was written while
    /// the instance is DISABLED, not just the two words TWIM also models.
    ///
    /// nrfx and Zephyr pinctrl program PSEL before setting ENABLE. On silicon
    /// there is one register file behind 0x508..=0x514, so every word reads
    /// back regardless of personality. The model broadcast PSEL WRITES to both
    /// halves but dispatched READS to TWIM, which models only SCL (0x508) and
    /// SDA (0x50C) — so SPIM's MISO (0x510) and CSN (0x514) read 0.
    ///
    /// Caught on real hardware by nrf52_mmio_diff on 2026-08-09 (sim=0x0 vs
    /// hw=0x2E), which only runs with a board attached. This asserts it on a
    /// CI runner with no hardware.
    #[test]
    fn psel_block_reads_back_while_disabled() {
        let mut s = Nrf52SerialInstance::new();
        // ENABLE stays 0 — exactly the pinctrl ordering.
        for (off, val) in [(0x508u64, 40u32), (0x50C, 41), (0x510, 46), (0x514, 43)] {
            write32(&mut s, off, val);
        }
        for (off, val) in [(0x508u64, 40u32), (0x50C, 41), (0x510, 46), (0x514, 43)] {
            assert_eq!(
                read32(&s, off),
                val,
                "PSEL 0x{off:03X} must read back 0x{val:02X} while ENABLE=0"
            );
        }
    }
}
