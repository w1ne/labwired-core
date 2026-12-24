// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! ONE HOME FOR THE OFF-CHIP DEVICE VOCABULARY.
//!
//! Why this module exists
//! ======================
//! An *off-chip device* — a sensor on an I²C bus, a panel on SPI, a GPS on a
//! UART, a WS2812 strip watching a pad — is not part of any MCU. It is the
//! other side of a wire. The traits that say what such a thing can do are
//! therefore the engine's stable public vocabulary, and they were living
//! inside the four MCU-peripheral files that happened to call them first:
//! `I2cDevice` in `peripherals::i2c` next to the STM32 CR1/CR2 register file,
//! `SpiDevice` in `peripherals::spi`, `UartStreamDevice`/`UartStreamHost` in
//! `peripherals::uart`, and `GpioObserver` declared TWICE — once in
//! `peripherals::esp32::gpio` and once, byte for byte, in
//! `peripherals::esp32s3::gpio`.
//!
//! That placement is what makes a device change an engine change. It also
//! produced the duplication directly: a component that wanted to watch pad
//! edges on both ESP32 families had to write the same `impl` twice, because
//! the two families each owned a private copy of the same three-line contract.
//! Five components did (`servo`, `ws2812`, `stepper`, `declarative_h_bridge`,
//! `ili9341_parallel`) and every call site that accepted
//! an observer carried a two-trait bound (`SystemBus::install_gpio_observer`,
//! `AttachCtx::install_gpio_observer`) that no third family could satisfy
//! without a third declaration and a third `impl` on each.
//!
//! What is here
//! ============
//! The traits themselves, moved verbatim. **Nothing else changed**: the old
//! paths keep `pub use` re-exports, so every `impl`, bound, and intra-doc link
//! outside this module still resolves, and the behaviour is bit-identical.
//!
//! This is the cheap half of the split the remediation ledger's C-1 row is
//! about. Whether or not a `labwired-peripheral-api` crate is ever created,
//! the vocabulary now has one home to read and one place to change; if it is
//! created, this file is a `git mv` rather than surgery on four register
//! models.
//!
//! What is deliberately NOT here
//! =============================
//! The MCU-side controllers (`Uart`, `Spi`, `I2c`, `Esp32Gpio`,
//! `Esp32s3Gpio`). Those are register models of silicon and belong with their
//! families. The line this module draws is the wire, not the bus protocol.

use std::any::Any;
use std::sync::mpsc::{Receiver, Sender};

// ── I²C ─────────────────────────────────────────────────────────────────────
/// Controller capability for attaching a slave to a fixed-pin I2C host.
/// Routing-aware controller families retain their existing attachment path.
pub trait I2cSlaveHost {
    fn attach_slave(&mut self, device: Box<dyn I2cDevice>);

    /// Attach a slave with its declared physical route. Fixed-pin hosts keep
    /// their existing behavior; matrix-routed hosts override this capability
    /// and validate the route before accepting the attachment. The bus never
    /// needs to downcast a concrete I2C controller for this operation.
    fn attach_slave_with_route(
        &mut self,
        device: Box<dyn I2cDevice>,
        _route: Option<&std::collections::BTreeMap<String, String>>,
    ) -> anyhow::Result<()> {
        self.attach_slave(device);
        Ok(())
    }

    /// How this controller reaches pads through a GPIO output matrix, for a
    /// controller on a part where any I²C can drive any pad (the ESP32
    /// family). `None` — the default — for a controller with fixed pins.
    /// See [`crate::peripherals::i2c_matrix`].
    fn matrix_reach(&self) -> Option<crate::peripherals::i2c_matrix::I2cMatrixReach> {
        None
    }

    /// Hand this controller the chip's live output matrix. Called once at bus
    /// wiring time; ignored by a controller with fixed pins.
    fn set_pad_matrix(
        &mut self,
        _matrix: std::sync::Arc<dyn crate::peripherals::i2c_matrix::PadOutMatrix>,
    ) {
    }
}

pub trait I2cDevice: Send {
    /// Why this model can no longer answer, naming the part. `None`: healthy.
    /// The bus calls return plain bytes, so a model that failed inside one
    /// reports it here and the runtime stops the run.
    fn fault(&self) -> Option<&str> {
        None
    }

    /// Full protocol/device state for a mid-flight runtime resume. Unknown
    /// models decline instead of pretending their mutable state is empty.
    /// Decorators must opt in explicitly: a wrapper can own mutable supply
    /// or protocol state even when its readback is transparent.
    fn runtime_snapshot(&self) -> Option<Vec<u8>> {
        None
    }

    fn restore_runtime_snapshot(&mut self, _bytes: &[u8]) -> crate::SimResult<()> {
        Err(crate::SimulationError::NotImplemented(
            "I2C device does not support runtime snapshots".into(),
        ))
    }

    /// Optional transaction epoch. A change invalidates a controller selection.
    fn transaction_generation(&self) -> Option<u64> {
        None
    }
    fn address(&self) -> u8;
    /// Visit every 7-bit address declared by this device (and any downstream
    /// devices behind an I²C switch), transparently traversing decorators such
    /// as trace and supply wrappers regardless of live power/channel state.
    fn visit_declared_addresses(&self, f: &mut dyn FnMut(u8)) {
        if let Some(inner) = self.wrapped_device() {
            inner.visit_declared_addresses(f);
        } else {
            f(self.address());
        }
    }
    fn read(&mut self) -> u8;
    fn write(&mut self, data: u8);
    fn start(&mut self) {}
    fn stop(&mut self) {}

    /// Whether this device is an I2C bus switch with downstream devices.
    /// This describes its topology even when a supply wrapper is off.
    fn is_i2c_mux(&self) -> bool {
        false
    }

    /// Modeled pulse width in microseconds for PWM output `channel`. `None`
    /// includes static, absent, unsupported, and unknown outputs; it is not
    /// proof of silence. The query does not establish output-enable, servo
    /// power, or physical signal delivery.
    /// A servo declared with `source_address` / `source_channel` reads this.
    fn pwm_channel_pulse_us(&self, _channel: u8) -> Option<f64> {
        None
    }

    /// Nanoseconds this device holds SCL low after acknowledging each byte it
    /// receives and before each byte it sends (clock stretching). Default: none.
    /// Only controllers that model bus timing add it to the transfer.
    fn clock_stretch_ns(&self) -> u64 {
        0
    }

    /// What this device can show of itself — its own inspect evidence.
    ///
    /// The ONE place a an I²C device's artifacts are decided is the model
    /// itself, next to the buffers it owns. Default: nothing, which is correct
    /// for a sensor with no display surface and honest for anything else —
    /// absent means "this engine has nothing to show", never "the screen was
    /// blank". See [`crate::inspect::DeviceEvidence`] for why this is not a
    /// central match on concrete types.
    ///
    /// Implementations must read the model's REAL buffer and synthesize
    /// nothing; a panel that was never painted reports zero.
    fn artifacts(
        &self,
        _id: &str,
        _opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        Vec::new()
    }

    /// The named text logs this device records during a run (see
    /// [`crate::peripheral_log`]). `labwired test` reads them with
    /// `peripheral_log`, naming the device by its `external_devices:` id.
    ///
    /// Return every log the model keeps, also an empty one. Default: none.
    fn logs(&self) -> Vec<crate::peripheral_log::PeripheralLog> {
        Vec::new()
    }

    /// Does this device answer to `addr` on the wire *right now*?
    ///
    /// A plain slave owns exactly one address, so the default is the obvious
    /// `self.address() == addr` — every existing model keeps its behaviour with
    /// no edit. The hook exists for devices whose answered-address set is not a
    /// singleton and is not static: an I²C **bus switch** (TCA9548A) answers to
    /// its own control address *and*, while a channel is enabled, to every
    /// address reachable behind that channel. That set changes whenever
    /// firmware rewrites the switch's control register, so it cannot be
    /// flattened into one `address()` at attach time.
    ///
    /// Controllers MUST resolve a slave with this, never by comparing
    /// `address()` — a flat `position(|d| d.address() == addr)` is first-match
    /// and makes four identical sensors behind a mux collapse into one.
    fn claims_address(&self, addr: u8) -> bool {
        self.address() == addr
    }

    /// Tell the device which address the master just selected, immediately
    /// after [`claims_address`](Self::claims_address) returned `true` for it and
    /// before any `start`/`write`/`read`/`stop` of that transaction.
    ///
    /// Default no-op: a single-address slave already knows who it is. A bus
    /// switch uses it to decide whether this transaction targets its own
    /// control register or is to be forwarded to the downstream device(s) that
    /// claim `addr` on the currently enabled channel(s).
    fn select_address(&mut self, addr: u8) {
        let _ = addr;
    }

    /// Walk every [`SimInput`](crate::sim_input::SimInput) surface this device
    /// exposes, including devices nested *behind* it. Returns `true` if `f`
    /// asked to stop early.
    ///
    /// The default is exactly the old behaviour — a device offers at most its
    /// own [`as_sim_input_mut`](Self::as_sim_input_mut). It is overridden by
    /// containers (the TCA9548A mux) so their children stay reachable from the
    /// ONE stimulus walk in [`crate::bus::SystemBus::for_each_sim_input`].
    /// Without it, putting a sensor behind a mux would silently subtract it
    /// from `list_inputs` / `set_input` — the same class of invisible-device
    /// bug the controller-level seam was introduced to kill.
    fn for_each_sim_input(
        &mut self,
        f: &mut dyn FnMut(&mut dyn crate::sim_input::SimInput) -> bool,
    ) -> bool {
        match self.as_sim_input_mut() {
            Some(si) => f(si),
            None => false,
        }
    }
    /// Readback through a transparent decorator. Wire operations, mutable
    /// inputs and power gating still belong to the decorator itself.
    fn wrapped_device(&self) -> Option<&dyn I2cDevice> {
        None
    }
    fn wrapped_device_mut(&mut self) -> Option<&mut dyn I2cDevice> {
        None
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        self.wrapped_device()?.as_any()
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        self.wrapped_device_mut()?.as_any_mut()
    }
    /// Runtime-drivable view of this device, if it accepts simulated input.
    /// Overridden by input devices (accelerometers, …) so the generic
    /// [`crate::Machine::set_input`] resolver can reach them without a
    /// downcast. Default `None` = not an input device.
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn crate::sim_input::SimInput> {
        None
    }

    /// Advance this device's free-running sample/measurement clock by `us`
    /// microseconds of wall-clock time.
    ///
    /// Real sensors sample on their own oscillator, independent of when the CPU
    /// gets around to reading them: a PPG FIFO keeps filling at its configured
    /// rate whether or not firmware is draining it. A bus master that knows the
    /// elapsed wall-clock calls this on a slave immediately before servicing it,
    /// so a *late* poll observes exactly the samples that accrued while the CPU
    /// was busy elsewhere — and a FIFO that was allowed to overrun reports the
    /// overflow it really would have. Without this hook a model only advances on
    /// the very transactions that would have prevented the overflow, which hides
    /// precisely the CPU-starvation failures worth simulating.
    ///
    /// Default no-op: a purely register-mapped device has no clock to advance.
    fn advance_time_us(&mut self, _us: u64) {}

    /// **Tier 2 pin drive.** Hand back, and clear, the `(pin role, level)`
    /// transitions this device wants put on pads — an INT or DRDY line a
    /// declarative part's rules asserted.
    ///
    /// Why the device does not drive the pad itself: an I²C slave lives inside
    /// its CONTROLLER, not on the bus, and nothing it can reach has a GPIO in
    /// it. Handing back primitives instead keeps the narrow
    /// [`DevicePins`](crate::bus::DevicePins) port intact — the bus resolves the
    /// role to `(address, bit)` from a map it built at attach and writes it
    /// there, so no engine type crosses into a device model and
    /// `bus_resident_device_port.rs` keeps passing unchanged.
    ///
    /// The roles are the descriptor's `outputs:` names, not pad labels: a model
    /// never learns which pin it was wired to. Transition-only — a device that
    /// re-asserts a level it already holds returns nothing.
    ///
    /// Default: empty. Every hand-written model and every Tier-1 descriptor
    /// drives no pins, and this costs them one `Vec::new()` that the bus's
    /// `is_empty()` check discards.
    fn take_pin_drives(&mut self) -> Vec<(String, bool)> {
        Vec::new()
    }
}

// ── SPI ─────────────────────────────────────────────────────────────────────
/// How an attached slave latches the SPI wire — the opt-in fidelity switch.
///
/// [`Byte`](Self::Byte) is the default: the engine consults the device once per
/// frame at the frame boundary. [`Edge`](Self::Edge) opts a device into
/// edge-accurate sampling on the STM32 classic/FIFO bit engine and ESP32-C3
/// GP-SPI. Other controllers reject an opt-in device at config time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpiSampling {
    /// Frame-boundary byte exchange. The default; costs nothing per bit.
    #[default]
    Byte,
    /// Edge-accurate slave, strapped for this CPOL/CPHA.
    Edge { cpol: bool, cpha: bool },
}

impl SpiSampling {
    /// Build an edge-sampling mode from the usual SPI mode number
    /// (bit 1 = CPOL, bit 0 = CPHA): 0 → (0,0) … 3 → (1,1).
    pub const fn edge_mode(mode: u8) -> Self {
        Self::Edge {
            cpol: mode & 0b10 != 0,
            cpha: mode & 0b01 != 0,
        }
    }
}

/// One required supply and the model's supported operating envelope.
#[derive(Debug, Clone, Copy)]
pub struct DeviceSupplyRail {
    pub name: &'static str,
    pub min_v: f64,
    pub max_v: f64,
}

/// GPIO ownership per attached slave, in controller attachment order.
/// An undriven pin only releases a device if GPIO previously drove it.
/// This leaves explicitly selected devices and unwired CS pins alone.
#[derive(Debug, Clone, Default)]
pub(crate) struct SpiCsOutputs(Vec<bool>);

impl SpiCsOutputs {
    /// Apply a sampled CS level and report a release edge.
    pub(crate) fn sync(
        &mut self,
        index: usize,
        device: &mut dyn SpiDevice,
        level: Option<bool>,
    ) -> bool {
        if index >= self.0.len() {
            self.0.resize(index + 1, false);
        }
        let driven = std::mem::replace(&mut self.0[index], level.is_some());
        let selected = match level {
            Some(high) => device.cs_selected_at(high),
            None if driven => false,
            None => return false,
        };
        match (device.is_selected(), selected) {
            (false, true) => device.cs_select(),
            (true, false) => {
                device.cs_release();
                return true;
            }
            _ => {}
        }
        false
    }
}

/// Trait implemented by simulated SPI devices (peripherals attached to an SPI bus).
///
/// For v1, CS-pin-aware routing is not implemented: all transfers are broadcast
/// to every attached device and the first non-zero MISO byte wins.  This is
/// correct for single-device labs (MAX31855 alone).  CS-aware routing is noted
/// as a Phase 2 follow-up.
pub trait SpiDevice: Send {
    /// Why this model can no longer answer, naming the part. `None`: healthy.
    /// The bus calls return plain bytes, so a model that failed inside one
    /// reports it here and the runtime stops the run.
    fn fault(&self) -> Option<&str> {
        None
    }

    /// Explicit capability for a generic routed supply gate. The model must
    /// reset its volatile state on cutoff/restore and expose its actual power
    /// state. Unimplemented devices refuse routed power at attachment.
    fn supports_power_control(&self) -> bool {
        false
    }
    /// Every required rail and its supported operating envelope. A routed
    /// configuration must name all rails and cannot widen these limits.
    fn required_supply_rails(&self) -> &[DeviceSupplyRail] {
        &[]
    }
    fn power_state_changed(&mut self, _powered: bool) {}
    /// Publish a routed domain transition at the boundary without advancing
    /// device time or synthesizing a bus transaction.
    fn sync_supply_state(&mut self) {}
    /// How this device latches the wire. Default [`SpiSampling::Byte`].
    fn sampling(&self) -> SpiSampling {
        SpiSampling::Byte
    }
    fn needs_external_bus_poll(&self) -> bool {
        false
    }
    fn component_id(&self) -> Option<&str> {
        None
    }
    fn attach_can_bus(
        &mut self,
        _tx: Sender<crate::network::CanFrame>,
        _rx: Receiver<crate::network::CanFrame>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("SPI device is not a CAN controller")
    }
    fn poll_external_bus(&mut self) {}
    /// Called when the CS line goes low (chip is selected).
    fn cs_select(&mut self) {}
    /// Called when the CS line goes high (chip is released — flush state).
    fn cs_release(&mut self) {}
    /// SPI is full-duplex: master sends `mosi_byte`, device returns its current MISO byte.
    /// On read-only devices like MAX31855, `mosi_byte` is ignored.
    fn transfer(&mut self, mosi_byte: u8) -> u8;
    /// CS pin label this device is wired to (e.g. "PA4" or numeric pin ID). Used by the bus
    /// dispatcher to pick which device responds when the firmware drives a particular CS line.
    fn cs_pin(&self) -> &str;

    /// Daisy-chain position along a shared CS: **0 = closest to MOSI** (first DIN).
    /// Higher values are farther downstream (DOUT→DIN). Default 0 keeps every
    /// existing single-device attach byte-identical. The bus clocks a chain
    /// closest-first, feeding each device's DOUT into the next DIN.
    fn chain_index(&self) -> u32 {
        0
    }

    /// Record the configured [`chain_index`](Self::chain_index). No-op by
    /// default so hand-written stubs and test doubles stay untouched.
    fn set_chain_index(&mut self, _index: u32) {}

    /// True while CS is held (after [`cs_select`](Self::cs_select), before
    /// [`cs_release`](Self::cs_release)). Parts whose latch does not gate CLK
    /// also declare [`clocks_when_deselected`](Self::clocks_when_deselected).
    fn is_selected(&self) -> bool {
        false
    }

    /// Whether the shift register accepts clocks while the latch pin is high.
    /// MAX7219 LOAD only latches data; unlike MAX7221 CS, it does not gate CLK.
    fn clocks_when_deselected(&self) -> bool {
        false
    }

    /// Level of the CS pin that selects this device. Most SPI slaves select
    /// on CS low (the default); a few, such as the ST7920 in serial mode,
    /// select on CS high. Buses that derive selection from a GPIO level ask
    /// [`cs_selected_at`](Self::cs_selected_at) instead of assuming low.
    fn cs_active_high(&self) -> bool {
        false
    }

    /// Whether a CS pin driven to `high` selects this device.
    fn cs_selected_at(&self, high: bool) -> bool {
        high == self.cs_active_high()
    }

    /// The byte this device shifts out on MISO during the next frame, when it
    /// is fixed before that frames MOSI bits arrive, as a slaves shift
    /// register is loaded before the first clock. The next
    /// [`transfer`](Self::transfer) must return this same byte.
    ///
    /// A controller that exchanges whole bytes never asks. A bit-level master
    /// on GPIO pads ([`crate::peripherals::spi_gpio`]) must put MISO bits on
    /// the pad while MOSI is still arriving, so it asks first. `None` (the
    /// default): the device does not say, and its read-back cannot be put on
    /// a pad bit by bit.
    fn next_miso(&self) -> Option<u8> {
        None
    }

    /// What this device can show of itself — its own inspect evidence.
    ///
    /// The ONE place a a SPI device's artifacts are decided is the model
    /// itself, next to the buffers it owns. Default: nothing, which is correct
    /// for a sensor with no display surface and honest for anything else —
    /// absent means "this engine has nothing to show", never "the screen was
    /// blank". See [`crate::inspect::DeviceEvidence`] for why this is not a
    /// central match on concrete types.
    ///
    /// Implementations must read the model's REAL buffer and synthesize
    /// nothing; a panel that was never painted reports zero.
    fn artifacts(
        &self,
        _id: &str,
        _opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        Vec::new()
    }
    /// Data/Command (D/C) pin label this device observes, if any (e.g. "PB6").
    ///
    /// Displays like the Nokia 5110 (PCD8544) distinguish command bytes from
    /// pixel-data bytes by the level of a dedicated GPIO line rather than by
    /// byte semantics. When this returns `Some(pin)`, the bus latches that
    /// pin's current output level into the device via [`set_dc_level`] after
    /// each MMIO write, so the value is current by the time the firmware
    /// writes the SPI data register. Default `None` → the bus does no latching
    /// and the device infers framing from the protocol (ILI9341 / SSD1680).
    ///
    /// [`set_dc_level`]: SpiDevice::set_dc_level
    fn dc_pin(&self) -> Option<&str> {
        None
    }
    /// Latched level of the [`dc_pin`](SpiDevice::dc_pin) at transfer time,
    /// pushed by the bus. No-op for devices that do not observe a D/C line.
    fn set_dc_level(&mut self, _level: bool) {}
    /// Resolved `(ODR address, bit)` of the D/C line. The bus computes this
    /// once at install time (from [`dc_pin`](SpiDevice::dc_pin)) and records it
    /// via [`set_dc_source`]; thereafter the bus reads that GPIO output bit
    /// just before each transfer and pushes the level via [`set_dc_level`].
    /// Default `None` → no D/C latching.
    ///
    /// [`set_dc_source`]: SpiDevice::set_dc_source
    fn dc_source(&self) -> Option<(u64, u8)> {
        None
    }
    /// Bus-side setter recording the resolved D/C `(ODR address, bit)`.
    fn set_dc_source(&mut self, _odr_addr: u64, _bit: u8) {}
    /// Concrete readback through a transparent decorator. Transfers, mutable
    /// simulation inputs and power gating remain owned by the decorator.
    /// A leaf device keeps the default `None` unless it exposes readback.
    fn wrapped_device(&self) -> Option<&dyn SpiDevice> {
        None
    }
    fn wrapped_device_mut(&mut self) -> Option<&mut dyn SpiDevice> {
        None
    }
    fn as_any(&self) -> Option<&dyn Any> {
        self.wrapped_device()?.as_any()
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        self.wrapped_device_mut()?.as_any_mut()
    }
    /// Runtime-drivable view of this device, if it accepts simulated input.
    /// Same contract as the hook on `I2cDevice`: input devices override it so
    /// the generic [`crate::Machine::set_input`] resolver can reach them
    /// without a downcast. Default `None` = not an input device.
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn crate::sim_input::SimInput> {
        None
    }
    /// Binary mid-flight snapshot for runtime resume. Default empty;
    /// override for stateful devices (e-paper panels with framebuffers,
    /// thermocouples with cached temperatures, etc.).
    fn runtime_snapshot(&self) -> Vec<u8> {
        Vec::new()
    }
    fn restore_runtime_snapshot(&mut self, _bytes: &[u8]) -> crate::SimResult<()> {
        Ok(())
    }

    /// Advance this device's free-running sample/measurement clock by `us`
    /// microseconds of simulated wall-clock time.
    ///
    /// Same contract, same units and same reason as
    /// [`I2cDevice::advance_time_us`] — a panel's busy line, a converter's
    /// conversion time and a FIFO's fill rate run on the device's own
    /// oscillator, not on when the CPU gets around to clocking the bus. The
    /// machine's central device-time drive hands every attached SPI device the
    /// SAME elapsed µs it hands every attached I²C slave
    /// ([`crate::Peripheral::advance_attached_device_time_us`]), so a model
    /// never has to care which bus it hangs off to know how much time passed.
    ///
    /// Default no-op: a purely register-mapped device has no clock to advance.
    fn advance_time_us(&mut self, _us: u64) {}

    /// **Tier 2 pin drive.** Same contract, same units and same reason as
    /// [`I2cDevice::take_pin_drives`] — a declarative SPI part drives its DRDY
    /// or IRQ line the same way an I²C one drives INT, and the bus applies both
    /// through the one narrow pad port. Default: empty.
    fn take_pin_drives(&mut self) -> Vec<(String, bool)> {
        Vec::new()
    }
}

// ── UART stream ─────────────────────────────────────────────────────────────
/// A UART model that can host a [`UartStreamDevice`] — the contract an
/// inter-chip cross-link binds to.
///
/// This exists so the cross-link seam names a CAPABILITY rather than one
/// concrete struct. It used to downcast to [`Uart`], which silently excluded
/// every chip family with its own UART model: an ESP32-C3's `uart1` reported
/// "is not a UART" and two C3s could not be wired together at all. A new UART
/// model now joins by implementing this trait, not by editing the seam.
pub trait UartStreamHost {
    /// Optional console capture capability. False keeps existing family-specific
    /// attachment behavior; models may accept a bounded functional capture.
    fn attach_console_sink(
        &mut self,
        _sink: Option<std::sync::Arc<std::sync::Mutex<Vec<u8>>>>,
        _echo: bool,
    ) -> bool {
        false
    }

    /// Whether an ordinary peer can be attached without violating exclusivity.
    fn accepts_stream_attachment(&self) -> bool {
        true
    }

    /// Attach one epoch-aware protocol peer to an otherwise empty host.
    /// Default rejects: clearing a shared RX FIFO is unsafe without exclusivity.
    fn attach_exclusive_stream_device(
        &mut self,
        _dev: Box<dyn UartStreamDevice>,
    ) -> Result<(), String> {
        Err("UART does not support an exclusive generation-aware peer".into())
    }

    /// Fallible ordinary attachment, validating before any host side effects.
    /// Generation-aware peers must use the explicit exclusive capability so
    /// hosts cannot silently invalidate a shared legacy RX FIFO.
    fn try_attach_stream_device(&mut self, dev: Box<dyn UartStreamDevice>) -> Result<(), String> {
        if !self.accepts_stream_attachment() {
            return Err("UART already hosts an exclusive generation-aware peer".into());
        }
        if dev.stream_generation().is_some() {
            return Err("generation-aware peer requires explicit exclusive attachment".into());
        }
        self.attach_stream_device(dev);
        Ok(())
    }

    /// Low-level binding for a validated ordinary peer. Fallible attachment
    /// seams should use `try_attach_stream_device` instead.
    fn attach_stream_device(&mut self, dev: Box<dyn UartStreamDevice>);

    /// Wire an RS-485 transceiver (`uart_transceiver` primitive) between this
    /// UART and its stream peers. The default refuses: only a model that gates
    /// its TX and peer RX through [`crate::peripherals::rs485::Rs485Gate`] can
    /// honour DE and /RE.
    fn try_set_rs485_gate(
        &mut self,
        _gate: crate::peripherals::rs485::Rs485Gate,
    ) -> Result<(), String> {
        Err("this UART model has no RS-485 transceiver gate".into())
    }

    /// Stop mirroring TX to the console/capture sink. A cross-linked UART
    /// carries raw protocol octets, not console text, and letting those into
    /// the serial monitor floods it with binary that looks identical on both
    /// peers.
    fn detach_console_sink(&mut self);

    /// True when any attached peer carries protocol octets — the test
    /// `attach_uart_tx_sink` uses to leave a linked UART off the console sink.
    fn hosts_protocol_peer(&self) -> bool;

    /// Give `bytes` to the far side of the attached peer `device` (see
    /// [`UartStreamDevice::inject_remote`]). The default is for a host that
    /// cannot reach its peers.
    /// The `external_devices` ids of the attached peers that have one.
    fn peer_ids(&self) -> Vec<String> {
        Vec::new()
    }

    fn inject_peer_remote(&mut self, device: &str, _bytes: &[u8]) -> Result<(), String> {
        Err(format!(
            "this UART cannot give data to the far side of its peer '{device}'"
        ))
    }
}

/// Find the peer `device` in `streams` and give it `bytes` on its far side.
/// The one lookup every [`UartStreamHost::inject_peer_remote`] uses.
pub fn inject_remote_into(
    streams: &mut [Box<dyn UartStreamDevice>],
    device: &str,
    bytes: &[u8],
) -> Result<(), String> {
    let known: Vec<String> = streams
        .iter()
        .filter_map(|s| s.device_id().map(str::to_string))
        .collect();
    match streams.iter_mut().find(|s| s.device_id() == Some(device)) {
        Some(stream) => stream.inject_remote(bytes),
        None => Err(format!(
            "no device '{device}' is attached to this UART (attached: {})",
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        )),
    }
}

/// A device that emits bytes through the UART's RX path (e.g. a GPS module).
pub trait UartStreamDevice: Send {
    /// Why this model can no longer answer, naming the part. `None`: healthy.
    /// The bus calls return plain bytes, so a model that failed inside one
    /// reports it here and the runtime stops the run.
    fn fault(&self) -> Option<&str> {
        None
    }

    /// The current value of an integer variable this model lets a manifest
    /// observe. `None`: it has no such variable.
    fn observed(&self, _name: &str) -> Option<i64> {
        None
    }

    /// Epoch for a dedicated stream; a change invalidates delivered host RX.
    fn stream_generation(&self) -> Option<u64> {
        None
    }
    fn artifacts(
        &self,
        _id: &str,
        _opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        Vec::new()
    }
    /// Called periodically by the bus tick. Returns the next byte to push into UART RX,
    /// or None if no byte is pending. Implementations should respect `elapsed_us` to
    /// pace output (e.g. 9600 baud → ~1 ms/byte → emit one byte per ~1000 us tick).
    fn poll(&mut self, elapsed_us: u32) -> Option<u8>;
    /// Observe a byte transmitted by firmware on the TX path. Default: ignore.
    /// Bidirectional peers (e.g. an IO-Link master) override this to receive the
    /// device's responses, complementing `poll` which drives the RX path.
    fn on_tx_byte(&mut self, _byte: u8) {}

    /// True when this peer's traffic is raw protocol octets rather than console
    /// text, so the UART hosting it must be kept OFF the console capture sink.
    ///
    /// Without this, a node's link UART and its console UART push into the same
    /// buffer and the two byte streams splice together — a two-chip run prints
    /// `pPiInNgGer up` and no serial assertion can be trusted. Default `false`:
    /// an ordinary stream device (a GPS emitting NMEA) is console-safe.
    fn carries_protocol_octets(&self) -> bool {
        false
    }

    /// How many bytes this peer may emit within one 1 ms bus tick.
    ///
    /// The tick loop credits `elapsed_us` on the FIRST [`poll`] of a tick and
    /// passes `0` to the rest, so the extra calls only drain what the device
    /// has already earned — they never hand it more simulated time.
    ///
    /// Default `1` is the historical pacing and keeps every text-stream peer
    /// (GPS, HC-05, SIM800L, BG770A, IO-Link) byte-exact: one byte per
    /// millisecond is about 9600 baud, which is what they assume. A peer whose
    /// real link is faster MUST raise this, or the tick loop — not the wire —
    /// becomes the bottleneck: a 230400-baud scanner puts ~23 bytes on the
    /// wire per millisecond, so a budget of 1 delivers 4% of its stream and no
    /// frame ever completes.
    ///
    /// [`poll`]: UartStreamDevice::poll
    fn max_bytes_per_tick(&self) -> usize {
        1
    }

    /// True when this peer is paced by its OWN baud in real simulated time
    /// instead of the host's nominal one-byte-per-tick. Default `false`: every
    /// existing peer keeps the historical pacing byte for byte.
    ///
    /// A peer that returns `true` is handed `elapsed_us` of real device time
    /// (cycles since the last service at the machine's core clock) on the first
    /// `poll` of a service, and is responsible for releasing at most one byte
    /// per character time itself.
    fn paced_by_device(&self) -> bool {
        false
    }

    /// The line rate this peer runs at, for a host that wants to check its own
    /// programmed baud against it. Only reported by peers that
    /// [`paced_by_device`](UartStreamDevice::paced_by_device); `None` otherwise,
    /// so a host never raises a mismatch for a peer that did not opt in.
    fn declared_baud(&self) -> Option<u32> {
        None
    }

    /// The system.yaml `external_devices` id of this peer, if it has one. A
    /// test script names the peer by this id (`uart_injections: device:`).
    fn device_id(&self) -> Option<&str> {
        None
    }

    /// Bytes that arrive on the FAR side of this peer: for a radio module,
    /// data a remote station (a phone) sends over the air. The peer decides
    /// what to do with them, as the real part would (a Bluetooth module in
    /// transparent mode puts them on its UART TX only while a link is up).
    /// Default: this peer has no far side.
    fn inject_remote(&mut self, _bytes: &[u8]) -> Result<(), String> {
        Err("this device has no far side to give data to".to_string())
    }

    /// Microseconds of device time until this peer next has work (a reply
    /// that comes due, a timer). A host that does not poll on every tick uses
    /// it to wake in time. `None`: nothing is scheduled; the host polls at its
    /// idle rate. Default `None`.
    fn next_wake_us(&self) -> Option<u64> {
        None
    }

    /// Named logs this peer records (see [`crate::peripheral_log`]). The
    /// hosting UART returns them with its own, so a test script reads them as
    /// `peripheral_log: {peripheral: <the uart>, log: <name>}`. Default: none.
    fn logs(&self) -> Vec<crate::peripheral_log::PeripheralLog> {
        Vec::new()
    }

    fn as_any(&self) -> Option<&dyn Any> {
        None
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        None
    }
    /// Runtime-drivable view of this device, if it accepts simulated input.
    /// Same contract as the hook on `I2cDevice`: input devices override it so
    /// the generic [`crate::Machine::set_input`] resolver can reach them
    /// without a downcast. Default `None` = not an input device.
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn crate::sim_input::SimInput> {
        None
    }
}

// ── I2S ─────────────────────────────────────────────────────────────────────
/// A device on a serial-audio (I2S) bus.
///
/// I2S is not SPI with different framing, and modelling it as bytes on a wire
/// loses the one thing that decides whether a recording works: WHICH CHANNEL a
/// slot belongs to. So the unit here is a 32-bit slot plus the state of the
/// word clock, not a byte.
///
/// Per the EFR32xG26 reference manual section 20.3.3.8 (p.629): "A word
/// transmitted while the word clock is low is for the left channel, and a word
/// transmitted while the word clock is high is for the right." Every I2S part
/// picks a side, and a part addressed on the other side is silent rather than
/// broken -- which is why `right` is an argument and not something the device
/// infers.
pub trait I2sDevice: Send {
    /// The device's next 32-bit slot for this channel, MSB-aligned.
    ///
    /// A device that does not drive the requested channel returns 0: on real
    /// hardware its output is high-Z and the bus pulldown wins, so silence is
    /// the honest answer rather than the other channel's sample.
    fn next_slot(&mut self, right: bool) -> u32;

    /// Human-facing id, for evidence and stimulus routing.
    fn component_id(&self) -> Option<&str> {
        None
    }

    fn artifacts(
        &self,
        _id: &str,
        _opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        Vec::new()
    }

    /// Both halves are required for a downcast to work from outside. A
    /// one-sided impl compiles, passes every unit test, and wires nothing.
    fn as_any(&self) -> Option<&dyn Any> {
        None
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        None
    }
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn crate::sim_input::SimInput> {
        None
    }
}

// ── GPIO edge observation ───────────────────────────────────────────────────
/// Notified synchronously inside the bus write path on every GPIO pin
/// transition. Observers must not panic — a panic propagates out of
/// `bus.write_u8` and crashes the simulator.
pub trait GpioObserver: Send + Sync + std::fmt::Debug {
    fn on_pin_change(&self, pin: u8, from: bool, to: bool, sim_cycle: u64);

    /// Four-state companion of [`Self::on_pin_change`]: fired when a pad's
    /// `0`/`1`/`z`/`x` value changes, including a change of DRIVE that leaves
    /// the level alone (an output disabled into high-Z, an external driver
    /// fighting the output). `from`/`to` are the levels, as in
    /// `on_pin_change`. Default: ignored, so every existing observer is
    /// unchanged.
    fn on_pin_state_change(
        &self,
        _pin: u8,
        _from: bool,
        _to: bool,
        _from_state: crate::logic_capture::PadState,
        _to_state: crate::logic_capture::PadState,
        _sim_cycle: u64,
    ) {
    }

    /// Fired when the source that drives pad `pin` changes: the port's own
    /// output latch, an LEDC channel, or another peripheral signal through a
    /// pin matrix. A GPIO model that reports sources also calls this once per
    /// pad when the observer is added, so an observer can tell "this pad is on
    /// the latch" from "this port never says". `on_pin_change` sees only the
    /// latch; a pad a peripheral drives moves without it. Default: ignored.
    fn on_pad_source(&self, _pin: u8, _source: PadSource) {}
}

/// What drives a pad right now, as a GPIO model with a pin matrix reports it
/// through [`GpioObserver::on_pad_source`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadSource {
    /// The port's output latch, or nothing (output driver off).
    Latch,
    /// LEDC channel `channel`, numbered as the chip's LEDC model numbers the
    /// channels it reports to [`crate::peripherals::LedcDutyObserver`].
    Ledc(u8),
    /// Any other peripheral signal.
    Peripheral,
}

// ── Tier 2 pin-drive collection ─────────────────────────────────────────────

/// Take one I²C device's queued pin transitions and tag them with the device's
/// system.yaml id.
///
/// The id comes from the device's [`SimInput`](crate::sim_input::SimInput)
/// surface, which is where every attach path already stamps it
/// (`AttachCtx::attach_i2c_device`). A device with no stamped id is DROPPED
/// rather than guessed at: the bus resolves a role to a pad through a map keyed
/// by that id, so an unlabelled device has no pad to drive and driving someone
/// else's would be worse than driving none.
pub fn drain_i2c_pin_drives(dev: &mut dyn I2cDevice, out: &mut Vec<(String, String, bool)>) {
    let drives = dev.take_pin_drives();
    if drives.is_empty() {
        return;
    }
    let Some(id) = dev
        .as_sim_input_mut()
        .and_then(|si| si.component_id())
        .map(str::to_string)
    else {
        return;
    };
    out.extend(
        drives
            .into_iter()
            .map(|(role, level)| (id.clone(), role, level)),
    );
}

/// SPI twin of [`drain_i2c_pin_drives`]. Falls back to
/// [`SpiDevice::component_id`] for models that publish their id there rather
/// than through a stimulus surface.
pub fn drain_spi_pin_drives(dev: &mut dyn SpiDevice, out: &mut Vec<(String, String, bool)>) {
    let drives = dev.take_pin_drives();
    if drives.is_empty() {
        return;
    }
    let id = dev.component_id().map(str::to_string).or_else(|| {
        dev.as_sim_input_mut()
            .and_then(|si| si.component_id())
            .map(str::to_string)
    });
    let Some(id) = id else { return };
    out.extend(
        drives
            .into_iter()
            .map(|(role, level)| (id.clone(), role, level)),
    );
}
