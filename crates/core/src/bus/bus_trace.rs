//! Universal bus-transaction trace: tracing device wrappers + a shared log.
//!
//! A wrapper sits between any I²C/SPI master and its attached device, forwards
//! every trait call (so behaviour is unchanged, including `as_any` downcasts),
//! and records each transacted byte into a shared [`BusTrace`].
//!
//! ## One choke point (no per-callsite `set_bus_trace`)
//!
//! A slave is wrapped in exactly ONE place — the free functions [`wrap_i2c`] /
//! [`wrap_spi`] below — and those are reached through a single funnel:
//! [`crate::bus::SystemBus::attach_i2c_slave`] /
//! [`crate::bus::SystemBus::attach_spi_device`]. Controllers no longer carry a
//! trace handle and their raw `push_slave` / `push_device` methods do NOT wrap;
//! the only way to hand a controller a slave is through the bus funnel, which
//! always wraps. That makes it impossible to attach a device that bypasses the
//! trace: a controller family the funnel does not recognise is a hard error, not
//! a silently untraced bus (the failure mode that once shipped on ESP32-C3).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::peripherals::i2c::I2cDevice;
use crate::peripherals::spi::SpiDevice;

/// How many events the one shared ring holds before the oldest is evicted.
///
/// Raised from 1024 when UART and CAN moved in here. Before, each bus had its
/// own budget — 1024 shared by I²C+SPI, 512 per UART instance, 200 per CAN
/// controller — so a chatty UART could not evict an I²C address phase. With one
/// ring it can, and eviction is silent: an instrument that reconstructs
/// transactions from address phases just sees fewer transactions, not an error.
/// The budget therefore has to cover the busiest plausible lab (a display SPI
/// burst concurrent with sensor polling and console output), not one bus in
/// isolation. 4096 events is ≈330 KB worst case with 64-byte CAN-FD payloads,
/// which is affordable in wasm.
const BUS_TRACE_LIMIT: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum I2cSym {
    AddrWrite,
    AddrRead,
    Data,
}

/// Which way a byte or frame moved, from the MCU peripheral's point of view.
///
/// Serializes to `"tx"` / `"rx"` — byte-identical to the `&'static str` and
/// `String` direction fields this replaced on the per-peripheral UART and CAN
/// traces, so the browser sees no change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BusDir {
    Tx,
    Rx,
}

/// What transacted. The ENVELOPE ([`BusTraceEvent`]) is universal — one seq,
/// one cycle stamp, one bus name — while the payload stays honest about the
/// protocol: an I²C symbol is genuinely not a CAN frame, and flattening them
/// into a common struct would model neither well.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "protocol", rename_all = "lowercase")]
pub enum BusPayload {
    I2c {
        kind: I2cSym,
        byte: u8,
        ack: bool,
    },
    Spi {
        mosi: u8,
        miso: u8,
    },
    /// One octet on a UART's TX or RX line, recorded by the UART model itself
    /// (there is no attachable "slave" to wrap, unlike I²C/SPI).
    Uart {
        direction: BusDir,
        byte: u8,
    },
    /// One CAN / CAN-FD frame, from either the FDCAN (H5) or bxCAN (F1/F4)
    /// controller — both feed this one variant so instruments work across
    /// controller families.
    Can {
        direction: BusDir,
        id: u32,
        data: Vec<u8>,
        extended: bool,
        fd: bool,
        bitrate_switch: bool,
        remote: bool,
    },
}

/// One-line human summary of a payload, e.g. `addr 0x48 W ack`,
/// `data 0x0f nack`, `mosi 0x9f miso 0xef`, `tx 0x41`,
/// `rx id=0x7e0 ext fd [03 22]`.
///
/// I²C address phases print the 7-bit address and the direction bit, decoded
/// from the wire byte the trace records; every other byte prints as it moved.
impl std::fmt::Display for BusPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn dir(d: &BusDir) -> &'static str {
            match d {
                BusDir::Tx => "tx",
                BusDir::Rx => "rx",
            }
        }
        match self {
            BusPayload::I2c { kind, byte, ack } => {
                let ack = if *ack { "ack" } else { "nack" };
                match kind {
                    I2cSym::AddrWrite => write!(f, "addr {:#04x} W {ack}", byte >> 1),
                    I2cSym::AddrRead => write!(f, "addr {:#04x} R {ack}", byte >> 1),
                    I2cSym::Data => write!(f, "data {byte:#04x} {ack}"),
                }
            }
            BusPayload::Spi { mosi, miso } => write!(f, "mosi {mosi:#04x} miso {miso:#04x}"),
            BusPayload::Uart { direction, byte } => write!(f, "{} {byte:#04x}", dir(direction)),
            BusPayload::Can {
                direction,
                id,
                data,
                extended,
                fd,
                bitrate_switch,
                remote,
            } => {
                write!(f, "{} id={id:#x}", dir(direction))?;
                for (set, flag) in [
                    (*extended, "ext"),
                    (*fd, "fd"),
                    (*bitrate_switch, "brs"),
                    (*remote, "rtr"),
                ] {
                    if set {
                        write!(f, " {flag}")?;
                    }
                }
                f.write_str(" [")?;
                for (i, b) in data.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "{b:02x}")?;
                }
                f.write_str("]")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BusTraceEvent {
    pub seq: u64,
    /// Engine cycle counter at the moment the byte transacted, mirrored from the
    /// bus's `current_cycle` via the shared clock (see [`BusTrace::set_cycle`]).
    /// Lets the UI time-align protocol decode with sampled waveforms on one
    /// cycle axis. `0` until the machine has stepped at least once.
    pub cycle: u64,
    pub bus: String,
    pub payload: BusPayload,
}

#[derive(Debug, Default)]
pub struct BusTraceRing {
    seq: u64,
    events: VecDeque<BusTraceEvent>,
}

impl BusTraceRing {
    fn push(&mut self, cycle: u64, bus: &str, payload: BusPayload) {
        self.seq = self.seq.wrapping_add(1);
        if self.events.len() >= BUS_TRACE_LIMIT {
            self.events.pop_front();
        }
        self.events.push_back(BusTraceEvent {
            seq: self.seq,
            cycle,
            bus: bus.to_string(),
            payload,
        });
    }
    pub fn snapshot(&self) -> Vec<BusTraceEvent> {
        self.events.iter().cloned().collect()
    }
    /// Events pushed out of the ring because it was full.
    pub fn evicted(&self) -> u64 {
        self.seq.saturating_sub(self.events.len() as u64)
    }
}

/// Shared bus-trace handle: a ring-buffered event log plus a shared cycle clock
/// the bus advances once per step. Cloning shares both (Arc), so every wrapper
/// stamping into the log reads the same "now". Cheap to clone.
#[derive(Clone)]
pub struct BusTrace {
    ring: Arc<Mutex<BusTraceRing>>,
    clock: Arc<AtomicU64>,
}

impl Default for BusTrace {
    fn default() -> Self {
        Self::new()
    }
}

/// Deliberately does NOT lock the ring.
///
/// Peripherals that hold a handle derive `Debug`, and those `Debug` impls are
/// reached from panic paths and from `inspect`. Taking the trace mutex there
/// would let a formatter deadlock against a peripheral that is mid-`push` —
/// turning a diagnostic into a hang. The identity of the ring is what is
/// diagnostically interesting anyway; the contents are available via
/// `snapshot()`.
impl std::fmt::Debug for BusTrace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BusTrace")
            .field("ring", &Arc::as_ptr(&self.ring))
            .finish_non_exhaustive()
    }
}

impl BusTrace {
    pub fn new() -> Self {
        Self {
            ring: Arc::new(Mutex::new(BusTraceRing::default())),
            clock: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Publish the current engine cycle so subsequent trace events are stamped
    /// with it. Called by the bus once per step from `current_cycle`; a plain
    /// atomic store, no lock.
    pub fn set_cycle(&self, cycle: u64) {
        self.clock.store(cycle, Ordering::Relaxed);
    }

    /// Record one transacted symbol, stamped with the shared clock's "now".
    pub fn push(&self, bus: &str, payload: BusPayload) {
        let cycle = self.clock.load(Ordering::Relaxed);
        self.ring.lock().unwrap().push(cycle, bus, payload);
    }

    pub fn snapshot(&self) -> Vec<BusTraceEvent> {
        self.ring.lock().unwrap().snapshot()
    }

    /// Copy only matching CAN frames in capture order. A controller binding
    /// selects one bus and supplies its display name. None keeps all bus names.
    pub fn can_frames(
        &self,
        binding: Option<(&str, &str)>,
    ) -> Vec<crate::peripherals::fdcan::FdcanTraceFrame> {
        let ring = self.ring.lock().unwrap();
        ring.events
            .iter()
            .filter_map(|event| {
                let name = match binding {
                    Some((bus, _)) if event.bus != bus => return None,
                    Some((_, display)) => display,
                    None => &event.bus,
                };
                crate::peripherals::can_trace_frame(event, name)
            })
            .collect()
    }

    /// UART bytes newer than sequence number `after`, oldest first, as
    /// `(seq, cycle, bus, direction, byte)`. Walks the ring from its newest end
    /// and stops at `after`, so a caller that polls often pays only for the new
    /// events instead of copying the whole ring.
    pub fn uart_bytes_since(&self, after: u64) -> Vec<(u64, u64, String, BusDir, u8)> {
        let ring = self.ring.lock().unwrap();
        let mut out = Vec::new();
        for ev in ring.events.iter().rev() {
            if ev.seq <= after {
                break;
            }
            if let BusPayload::Uart { direction, byte } = &ev.payload {
                out.push((ev.seq, ev.cycle, ev.bus.clone(), *direction, *byte));
            }
        }
        out.reverse();
        out
    }

    /// The newest sequence number handed out so far.
    pub fn latest_seq(&self) -> u64 {
        self.ring.lock().unwrap().seq
    }

    /// Events the ring dropped because it was full (see [`BUS_TRACE_LIMIT`]).
    /// A check that finds no match in [`Self::snapshot`] reports this, so a
    /// lost event does not read as an event that never happened.
    pub fn evicted(&self) -> u64 {
        self.ring.lock().unwrap().evicted()
    }

    /// Whether two handles name the SAME ring — identity, not equal contents.
    ///
    /// This is what makes the one-home property checkable. A peripheral that
    /// was never handed the bus's handle keeps the orphan ring it was born
    /// with: it records happily, nobody reads it, and the instrument shows an
    /// empty panel with no error — the silent failure this module exists to
    /// prevent. Comparing snapshots could not tell that apart (two empty rings
    /// are equal); comparing `Arc` identity can.
    pub fn same_ring(&self, other: &BusTrace) -> bool {
        Arc::ptr_eq(&self.ring, &other.ring)
    }
}

/// Retained name for the shared handle type; every reference means [`BusTrace`].
pub type BusTraceLog = BusTrace;

pub fn new_log() -> BusTrace {
    BusTrace::new()
}

/// The single point at which an I²C slave is wrapped for tracing. Reached only
/// through [`crate::bus::SystemBus::attach_i2c_slave`] (and the nRF52 serial mux,
/// which must attach at build time) — never from a controller's own attach.
pub fn wrap_i2c(bus: &str, trace: &BusTrace, dev: Box<dyn I2cDevice>) -> Box<dyn I2cDevice> {
    Box::new(TracingI2cDevice::new(bus.to_string(), trace.clone(), dev))
}

/// The single point at which a SPI device is wrapped for tracing (see
/// [`wrap_i2c`]).
pub fn wrap_spi(bus: &str, trace: &BusTrace, dev: Box<dyn SpiDevice>) -> Box<dyn SpiDevice> {
    Box::new(TracingSpiDevice::new(bus.to_string(), trace.clone(), dev))
}

pub struct TracingI2cDevice {
    bus: String,
    trace: BusTrace,
    inner: Box<dyn I2cDevice>,
    expect_address: bool, // next write is the address byte (set on start())
    /// The address the master most recently selected on this device
    /// (`I2cDevice::select_address`). For a plain slave this is simply its own
    /// address; for a bus switch it is the *downstream* address currently being
    /// addressed, which is what actually appears in the address frame on the
    /// wire between MCU and switch. `None` until a controller selects, so the
    /// fallback stays `inner.address()` and low-level fixtures that never
    /// select trace exactly as before.
    selected: Option<u8>,
}

impl TracingI2cDevice {
    pub fn new(bus: String, trace: BusTrace, inner: Box<dyn I2cDevice>) -> Self {
        Self {
            bus,
            trace,
            inner,
            expect_address: false,
            selected: None,
        }
    }

    /// Address to put in a reconstructed address frame.
    fn wire_address(&self) -> u8 {
        self.selected.unwrap_or_else(|| self.inner.address())
    }
}

impl I2cDevice for TracingI2cDevice {
    fn runtime_snapshot(&self) -> Option<Vec<u8>> {
        let state = (
            0x4c57_4954u32,
            self.expect_address,
            self.selected,
            self.inner.runtime_snapshot()?,
        );
        Some(bincode::serialize(&state).expect("serialize I2C trace wrapper"))
    }

    fn restore_runtime_snapshot(&mut self, bytes: &[u8]) -> crate::SimResult<()> {
        let (tag, expect_address, selected, inner): (u32, bool, Option<u8>, Vec<u8>) =
            bincode::deserialize(bytes).map_err(|e| {
                crate::SimulationError::NotImplemented(format!("I2C trace snapshot decode: {e}"))
            })?;
        if tag != 0x4c57_4954 {
            return Err(crate::SimulationError::NotImplemented(
                "I2C trace snapshot tag mismatch".into(),
            ));
        }
        self.inner.restore_runtime_snapshot(&inner)?;
        self.expect_address = expect_address;
        self.selected = selected;
        Ok(())
    }

    fn is_i2c_mux(&self) -> bool {
        self.inner.is_i2c_mux()
    }

    fn transaction_generation(&self) -> Option<u64> {
        self.inner.transaction_generation()
    }
    fn address(&self) -> u8 {
        self.inner.address()
    }
    /// Forwarded, like everything else here. A decorator that let this fall
    /// through to the trait default would silently erase the wrapped panel's
    /// evidence — the device would still paint, still render, and report
    /// nothing — which is precisely the failure mode
    /// [`crate::inspect::DeviceEvidence`] exists to end.
    fn artifacts(
        &self,
        id: &str,
        opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        self.inner.artifacts(id, opts)
    }
    fn logs(&self) -> Vec<crate::peripheral_log::PeripheralLog> {
        self.inner.logs()
    }
    /// Forwarded: every attached slave is trace-wrapped, so a wrapper that
    /// fell through to the trait default would leave every servo wired to a
    /// PWM controller output without a pulse.
    fn pwm_channel_pulse_us(&self, channel: u8) -> Option<f64> {
        self.inner.pwm_channel_pulse_us(channel)
    }
    fn claims_address(&self, addr: u8) -> bool {
        self.inner.claims_address(addr)
    }
    fn clock_stretch_ns(&self) -> u64 {
        self.inner.clock_stretch_ns()
    }
    fn select_address(&mut self, addr: u8) {
        self.selected = Some(addr);
        self.inner.select_address(addr);
    }
    fn for_each_sim_input(
        &mut self,
        f: &mut dyn FnMut(&mut dyn crate::sim_input::SimInput) -> bool,
    ) -> bool {
        self.inner.for_each_sim_input(f)
    }
    fn start(&mut self) {
        self.expect_address = true;
        self.inner.start();
    }
    fn stop(&mut self) {
        self.inner.stop();
    }
    /// Forward the wall-clock advance to the wrapped device. Without this the
    /// trace wrapper swallows the master's `advance_time_us` call (the trait
    /// default is a no-op), so a real sensor behind the trace — e.g. a MAX30102
    /// on the nRF54L TWIM — would never advance its own sample clock and its
    /// FIFO could never overrun under CPU starvation. Completing the wall-clock
    /// change means the wrapper must be transparent to it.
    fn advance_time_us(&mut self, us: u64) {
        self.inner.advance_time_us(us);
    }
    /// Transparent, for the same reason `advance_time_us` is: every attached
    /// slave is trace-wrapped, so a wrapper that swallowed the pin queue would
    /// make a Tier-2 part's INT line inert on every real bus while its unit
    /// tests — which wrap nothing — passed.
    fn take_pin_drives(&mut self) -> Vec<(String, bool)> {
        self.inner.take_pin_drives()
    }
    fn write(&mut self, data: u8) {
        // The master selects this device by address, then calls start() + write()/read().
        // The wrapper reconstructs the framing universally: the FIRST transfer after a
        // start() is the address (direction inferred: write => AddrWrite), using the
        // device's own address(); subsequent transfers are Data. No master cooperation
        // needed, so this works identically for every chip family.
        let addr_byte = self.wire_address() << 1; // write (R/W bit = 0)
        let kind = if self.expect_address {
            I2cSym::AddrWrite
        } else {
            I2cSym::Data
        };
        self.expect_address = false;
        self.inner.write(data);
        let byte = if matches!(kind, I2cSym::AddrWrite) {
            addr_byte
        } else {
            data
        };
        self.trace.push(
            &self.bus,
            BusPayload::I2c {
                kind,
                byte,
                ack: true,
            },
        );
        // When the first write IS the address frame, the data byte still flows to the
        // device; emit it as a following Data event so no payload byte is lost.
        if matches!(kind, I2cSym::AddrWrite) {
            self.trace.push(
                &self.bus,
                BusPayload::I2c {
                    kind: I2cSym::Data,
                    byte: data,
                    ack: true,
                },
            );
        }
    }
    fn read(&mut self) -> u8 {
        if self.expect_address {
            // A read transaction: synthesize the address frame (R) before the first byte.
            self.expect_address = false;
            let addr_byte = (self.wire_address() << 1) | 1; // read
            self.trace.push(
                &self.bus,
                BusPayload::I2c {
                    kind: I2cSym::AddrRead,
                    byte: addr_byte,
                    ack: true,
                },
            );
        }
        let b = self.inner.read();
        self.trace.push(
            &self.bus,
            BusPayload::I2c {
                kind: I2cSym::Data,
                byte: b,
                ack: true,
            },
        );
        b
    }
    fn wrapped_device(&self) -> Option<&dyn crate::peripherals::device::I2cDevice> {
        Some(self.inner.as_ref())
    }
    fn wrapped_device_mut(&mut self) -> Option<&mut dyn crate::peripherals::device::I2cDevice> {
        Some(self.inner.as_mut())
    }
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn crate::sim_input::SimInput> {
        self.inner.as_sim_input_mut()
    }
}

pub struct TracingSpiDevice {
    bus: String,
    trace: BusTrace,
    inner: Box<dyn SpiDevice>,
}

impl TracingSpiDevice {
    pub fn new(bus: String, trace: BusTrace, inner: Box<dyn SpiDevice>) -> Self {
        Self { bus, trace, inner }
    }
}

impl SpiDevice for TracingSpiDevice {
    fn required_supply_rails(&self) -> &[crate::peripherals::device::DeviceSupplyRail] {
        self.inner.required_supply_rails()
    }
    fn supports_power_control(&self) -> bool {
        self.inner.supports_power_control()
    }
    fn power_state_changed(&mut self, powered: bool) {
        self.inner.power_state_changed(powered);
    }
    fn sync_supply_state(&mut self) {
        self.inner.sync_supply_state();
    }
    /// Forwarded like everything else here: a decorator that fell through to
    /// the trait default would silently downgrade an edge-sampling device back
    /// to the byte-level path — the device would opt in, the engine would never
    /// hear about it, and the mode mismatch would keep exchanging clean bytes.
    fn sampling(&self) -> crate::peripherals::spi::SpiSampling {
        self.inner.sampling()
    }
    fn needs_external_bus_poll(&self) -> bool {
        self.inner.needs_external_bus_poll()
    }
    fn component_id(&self) -> Option<&str> {
        self.inner.component_id()
    }
    fn attach_can_bus(
        &mut self,
        tx: std::sync::mpsc::Sender<crate::network::CanFrame>,
        rx: std::sync::mpsc::Receiver<crate::network::CanFrame>,
    ) -> anyhow::Result<()> {
        self.inner.attach_can_bus(tx, rx)
    }
    fn poll_external_bus(&mut self) {
        self.inner.poll_external_bus();
    }
    fn cs_select(&mut self) {
        self.inner.cs_select();
    }
    /// Forwarded, like everything else here. A decorator that let this fall
    /// through to the trait default would silently erase the wrapped panel's
    /// evidence — the device would still paint, still render, and report
    /// nothing — which is precisely the failure mode
    /// [`crate::inspect::DeviceEvidence`] exists to end.
    fn artifacts(
        &self,
        id: &str,
        opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        self.inner.artifacts(id, opts)
    }
    fn cs_release(&mut self) {
        self.inner.cs_release();
    }
    fn transfer(&mut self, mosi: u8) -> u8 {
        let miso = self.inner.transfer(mosi);
        self.trace.push(&self.bus, BusPayload::Spi { mosi, miso });
        miso
    }
    fn cs_pin(&self) -> &str {
        self.inner.cs_pin()
    }
    fn chain_index(&self) -> u32 {
        self.inner.chain_index()
    }
    fn set_chain_index(&mut self, index: u32) {
        self.inner.set_chain_index(index);
    }
    fn is_selected(&self) -> bool {
        self.inner.is_selected()
    }
    fn clocks_when_deselected(&self) -> bool {
        self.inner.clocks_when_deselected()
    }
    fn cs_active_high(&self) -> bool {
        self.inner.cs_active_high()
    }
    fn next_miso(&self) -> Option<u8> {
        self.inner.next_miso()
    }
    fn dc_pin(&self) -> Option<&str> {
        self.inner.dc_pin()
    }
    fn set_dc_level(&mut self, level: bool) {
        self.inner.set_dc_level(level);
    }
    fn dc_source(&self) -> Option<(u64, u8)> {
        self.inner.dc_source()
    }
    fn set_dc_source(&mut self, odr_addr: u64, bit: u8) {
        self.inner.set_dc_source(odr_addr, bit);
    }
    fn wrapped_device(&self) -> Option<&dyn SpiDevice> {
        Some(self.inner.as_ref())
    }
    fn wrapped_device_mut(&mut self) -> Option<&mut dyn SpiDevice> {
        Some(self.inner.as_mut())
    }
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn crate::sim_input::SimInput> {
        self.inner.as_sim_input_mut()
    }
    fn runtime_snapshot(&self) -> Vec<u8> {
        self.inner.runtime_snapshot()
    }
    fn restore_runtime_snapshot(&mut self, bytes: &[u8]) -> crate::SimResult<()> {
        self.inner.restore_runtime_snapshot(bytes)
    }
    /// Same transparency requirement as the I²C wrapper above: swallowing this
    /// would leave every trace-wrapped SPI device — which is every device
    /// attached through `SystemBus::attach_spi_device` — frozen in time while
    /// the machine believed it was driving them.
    fn advance_time_us(&mut self, us: u64) {
        self.inner.advance_time_us(us);
    }
    /// Transparent — see the I²C twin above.
    fn take_pin_drives(&mut self) -> Vec<(String, bool)> {
        self.inner.take_pin_drives()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peripherals::i2c::I2cDevice;

    struct Dev {
        addr: u8,
    }
    impl I2cDevice for Dev {
        fn address(&self) -> u8 {
            self.addr
        }
        fn read(&mut self) -> u8 {
            0xC7
        }
        fn write(&mut self, _b: u8) {}
        fn as_any(&self) -> Option<&dyn std::any::Any> {
            Some(self)
        }
        fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
            Some(self)
        }
    }

    #[test]
    fn evicted_counts_events_the_full_ring_dropped() {
        let log = new_log();
        let tx = BusPayload::Uart {
            direction: BusDir::Tx,
            byte: 0x41,
        };
        for _ in 0..BUS_TRACE_LIMIT {
            log.push("uart1", tx.clone());
        }
        assert_eq!(log.evicted(), 0);
        log.push("uart1", tx.clone());
        log.push("uart1", tx);
        assert_eq!(log.evicted(), 2);
        assert_eq!(log.snapshot().len(), BUS_TRACE_LIMIT);
    }

    #[test]
    fn tracing_i2c_wrapper_records_writes_and_is_transparent_to_downcast() {
        use crate::peripherals::components::supply_domain::{GatedI2cDevice, SupplyGate};
        for gated in [false, true] {
            let log = new_log();
            let mut bus = crate::bus::SystemBus::empty();
            let domain = bus.register_supply_domain("external", 2.7).unwrap();
            let inner: Box<dyn I2cDevice> = if gated {
                // Nested decorators preserve the same concrete readback even
                // while the supply gate refuses wire traffic.
                Box::new(GatedI2cDevice::new(
                    Box::new(TracingI2cDevice::new(
                        "inner".into(),
                        new_log(),
                        Box::new(Dev { addr: 0x1E }),
                    )),
                    SupplyGate::routed(domain, true),
                ))
            } else {
                Box::new(Dev { addr: 0x1E })
            };
            let mut w = TracingI2cDevice::new("i2c1".into(), log.clone(), inner);
            assert_eq!(I2cDevice::claims_address(&w, 0x1E), !gated);
            // Transparency remains available before powering the device.
            for mutable in [false, true] {
                let any: &dyn std::any::Any = if mutable {
                    I2cDevice::as_any_mut(&mut w).expect("wrapper forwards mutable readback")
                } else {
                    I2cDevice::as_any(&w).expect("wrapper forwards immutable readback")
                };
                assert!(
                    any.downcast_ref::<Dev>().is_some(),
                    "readback must forward to inner"
                );
            }
            bus.update_supply_domain("external", 3.3).unwrap();
            assert!(I2cDevice::claims_address(&w, 0x1E));
            I2cDevice::write(&mut w, 0xAF);
            let snap = log.snapshot();
            assert_eq!(snap.len(), 1);
            assert_eq!(snap[0].bus, "i2c1");
            match &snap[0].payload {
                BusPayload::I2c { byte, .. } => assert_eq!(*byte, 0xAF),
                _ => panic!("wrong payload"),
            }
        }
    }

    #[test]
    fn nested_spi_wrappers_preserve_readback_inputs_and_power_gate() {
        use crate::peripherals::components::{
            bmi270_spi::Bmi270Spi,
            supply_domain::{GatedSpiDevice, SupplyGate},
        };
        for powered in [false, true] {
            let log = new_log();
            let gated = GatedSpiDevice::new(
                Box::new(TracingSpiDevice::new(
                    "inner".into(),
                    new_log(),
                    Box::new(Bmi270Spi::new("PA4").unwrap()),
                )),
                SupplyGate::legacy(powered),
            )
            .unwrap();
            let mut device = TracingSpiDevice::new("spi1".into(), log.clone(), Box::new(gated));
            assert!(device.as_any().unwrap().is::<Bmi270Spi>());
            assert!(device.as_any_mut().unwrap().is::<Bmi270Spi>());
            // Physical stimulus and inspection stay reachable with the rail off.
            let input = device.as_sim_input_mut().unwrap();
            assert!(!input.input_channels().is_empty());
            input.set_component_id("imu-probe".into());
            assert_eq!(device.component_id(), Some("imu-probe"));
            // Transparent readback must not bypass the wire's supply gate.
            device.cs_select();
            device.cs_release();
            device.advance_time_us(450);
            device.cs_select();
            device.transfer(0x80);
            device.transfer(0);
            assert_eq!(device.transfer(0), if powered { 0x24 } else { 0xff });
            device.cs_release();
            assert_eq!(log.snapshot().len(), 3);
        }
    }

    /// Regression guard: the trace wrapper MUST forward `advance_time_us` to the
    /// inner device. Every I²C slave on the nRF54L TWIM is wrapped here, so a
    /// wrapper that swallows the master's wall-clock advance leaves a real
    /// sensor's sample clock frozen — its FIFO can never overrun under CPU
    /// starvation, and the whole BLE-contention model silently reads zero. The
    /// production path is `factory → wrap_i2c → TWIM`, which the TWIM's own
    /// unit test (an *unwrapped* mock) does not exercise; this closes that gap.
    #[test]
    fn tracing_i2c_wrapper_forwards_advance_time_us() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Arc;

        struct Timed {
            advanced_us: Arc<AtomicU64>,
        }
        impl I2cDevice for Timed {
            fn address(&self) -> u8 {
                0x57
            }
            fn read(&mut self) -> u8 {
                0
            }
            fn write(&mut self, _b: u8) {}
            fn advance_time_us(&mut self, us: u64) {
                self.advanced_us.fetch_add(us, Ordering::Relaxed);
            }
        }

        let advanced = Arc::new(AtomicU64::new(0));
        let mut w = wrap_i2c(
            "twi21",
            &new_log(),
            Box::new(Timed {
                advanced_us: advanced.clone(),
            }),
        );

        I2cDevice::advance_time_us(&mut *w, 1234);

        assert_eq!(
            advanced.load(Ordering::Relaxed),
            1234,
            "the trace wrapper must be transparent to advance_time_us"
        );
    }

    #[test]
    fn events_are_stamped_with_the_shared_clock_cycle() {
        let log = new_log();
        let mut w = TracingI2cDevice::new("i2c1".into(), log.clone(), Box::new(Dev { addr: 0x1E }));
        // First byte transacts at cycle 0 (clock never advanced).
        I2cDevice::write(&mut w, 0x01);
        // Advance the shared clock, then transact again.
        log.set_cycle(4242);
        I2cDevice::write(&mut w, 0x02);
        let snap = log.snapshot();
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].cycle, 0, "first event predates any step");
        assert_eq!(
            snap[1].cycle, 4242,
            "second event carries the advanced cycle"
        );
    }

    #[test]
    fn can_projection_keeps_capture_cycles_across_buses_and_skips_other_traffic() {
        let trace = BusTrace::new();
        let push = |bus, cycle| {
            trace.set_cycle(cycle);
            trace.push(
                bus,
                BusPayload::Can {
                    direction: BusDir::Rx,
                    id: 1,
                    data: vec![0x5b],
                    extended: false,
                    fd: false,
                    bitrate_switch: false,
                    remote: false,
                },
            );
        };
        push("can1", 0);
        trace.push("spi", BusPayload::Spi { mosi: 0, miso: 1 });
        push("can2", 1u64 << 33);
        let all = trace.can_frames(None);
        assert_eq!(
            all,
            crate::peripherals::can_trace_snapshot_all(&trace.snapshot())
        );
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].cycle, all[1].cycle), (0, 1u64 << 33));
        let one = trace.can_frames(Some(("can2", "ecu")));
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].peripheral, "ecu");
        assert_eq!(one[0].seq, all[1].seq);
    }

    #[test]
    fn payload_summaries_name_what_moved() {
        let i2c = |kind, byte, ack| BusPayload::I2c { kind, byte, ack }.to_string();
        assert_eq!(i2c(I2cSym::AddrWrite, 0x90, true), "addr 0x48 W ack");
        assert_eq!(i2c(I2cSym::AddrRead, 0x91, false), "addr 0x48 R nack");
        assert_eq!(i2c(I2cSym::Data, 0x0F, true), "data 0x0f ack");
        assert_eq!(
            BusPayload::Spi {
                mosi: 0x9F,
                miso: 0xEF
            }
            .to_string(),
            "mosi 0x9f miso 0xef"
        );
        assert_eq!(
            BusPayload::Uart {
                direction: BusDir::Rx,
                byte: 0x41
            }
            .to_string(),
            "rx 0x41"
        );
        let can = BusPayload::Can {
            direction: BusDir::Tx,
            id: 0x7E0,
            data: vec![0x03, 0x22],
            extended: true,
            fd: false,
            bitrate_switch: false,
            remote: false,
        };
        assert_eq!(can.to_string(), "tx id=0x7e0 ext [03 22]");
    }
}
