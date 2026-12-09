// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP32-C3 GP-SPI2 master controller (`SPI2` / FSPI, `0x6002_4000`) — the
//! general-purpose SPI master the firmware drives via the `spi_master` /
//! Arduino `SPI` drivers, DISTINCT from the flash controllers SPI0/SPI1.
//!
//! The ESP32-C3 GP-SPI is the SAME Espressif IP family as the ESP32-S3's SPI2
//! (see [`crate::peripherals::esp32s3::gpspi::Esp32s3Spi`]). The register map,
//! the `SPI_CMD.USR` launch handshake, the `SPI_MS_DLEN` bit-length field and
//! the `SPI_DMA_INT_*` block are byte-for-byte identical — verified against
//! `configs/peripherals/esp32c3/spi2.yaml` (SVD-sourced): `TRANS_DONE` is bit
//! 12, the 21 architected interrupt bits span [20:0], `SLAVE.SOFT_RESET` is bit
//! 27 and `DMA_CONF` AFIFO-reset strobes are bits 29/30/31 on both parts.
//!
//! ## C3-vs-S3 differences (all from the C3 `spi2.yaml`)
//!
//!   * Interrupt-matrix source: the C3 routes GP-SPI2 through interrupt-matrix
//!     source **19** (`SPI_INTR_2_MAP` lives at register offset 76 = `4 * 19`
//!     in `interrupt_core0.yaml`), NOT the S3's Xtensa ordinal 21.
//!   * `DMA_CONF` reset value is `0x0000_0000` (S3 resets it to `0x0000_0003`).
//!   * `DATE` reset value is `0x0200_7220` (S3 = `0x0210_1190`).
//!   * The C3 SVD omits the `SPI_DMA_INT_SET` register at 0x44 (W1S software-set
//!     of raw interrupt bits) that the S3 declares — so 0x44 is a hole here.
//!
//! ## Transaction model (CPU / W-buffer full-duplex)
//!
//! A master programs the transfer bit length (`SPI_MS_DLEN`) and the MOSI
//! payload into `W0..W15`, then sets `SPI_CMD.USR` (bit 24) to launch and
//! busy-polls `!(CMD & USR)` for completion. We run the transaction
//! IMMEDIATELY on the CPU data path: each MOSI byte read out of the `W0..W15`
//! window (little-endian within each word) is exchanged with the attached
//! [`SpiDevice`]s and the returned MISO byte is written back into the same
//! window (genuine full-duplex). With no device on the bus the MISO line floats
//! pulled-high, so every byte reads `0xFF` — exactly the all-ones a real
//! controller shifts in from an idle bus. Then `USR` auto-clears (so the
//! firmware's poll exits) and `SPI_TRANS_DONE` latches in `SPI_DMA_INT_RAW`.
//!
//! ## GPIO chip select
//!
//! A device may name a plain GPIO `cs_pin` (Arduino `digitalWrite` CS, e.g.
//! GPIO7 on the DevKitM-1). The bus watches the port that owns that pin; on a
//! write it calls [`Self::sync_gpio_chip_selects`], which records the level
//! and delivers `cs_select` / `cs_release` on the edges. [`Self::exchange_byte`]
//! then skips a deselected device, so holding CS high leaves MISO floating
//! (0xFF) instead of reading the chip. A `cs_pin` that is not a GPIO output
//! leaves the device on the old pass-through path, exactly as before.
//!
//! ## GDMA data path (`SPI_DMA_CONF.DMA_TX_ENA` / `DMA_RX_ENA`)
//!
//! With DMA enabled the MOSI bytes come from what the GDMA OUT link bound to
//! SPI2 pushed into the controller ([`Peripheral::gdma_out_load`]) and the
//! MISO bytes go to its IN link instead of `W0..W15`, with no 64-byte limit.
//! The transaction completes — `USR` clears and `SPI_TRANS_DONE` latches —
//! when the GDMA has written the received bytes to memory
//! ([`Peripheral::gdma_in_delivered`]), so firmware that sees it done finds
//! its buffer filled. See [`crate::peripherals::esp_gdma`].
//!
//! `tick()` emits the controller's intr-matrix source while `INT_ST != 0`,
//! mirroring the I²C / UART pattern; the bus routes it through the per-core
//! interrupt matrix.

use crate::peripherals::esp_gpspi_wire::EspSpiWire;
use crate::peripherals::spi::{
    edge_miso_wire, edge_slave_capture, SpiDevice, SpiSampling, WireMode,
};
use crate::{CycleClock, Peripheral, PeripheralTickResult, SimResult};

/// ESP32-C3 core clock. The GP-SPI divisors count APB ticks, and the engine's
/// cycle axis is CPU cycles, so the narration scales by `CPU_CLOCK_HZ /
/// APB_CLK_HZ` — the same conversion `esp_uart` applies to its baud divisor.
/// The C3 runs its core at 160 MHz; the S3's copy of this model says 240.
const CPU_CLOCK_HZ: u64 = 160_000_000;

pub const SPI2_BASE: u32 = 0x6002_4000;
pub const SPI2_SIZE: u64 = 0x1000;

/// ESP32-C3 GP-SPI2 interrupt-matrix source number.
///
/// On the C3 (RISC-V) the firmware programs `SPI_INTR_2_MAP` in the interrupt
/// matrix at offset `4 * source`; the C3 `interrupt_core0.yaml` places that
/// register at offset 76 = `4 * 19`, so the source index is 19 — NOT the S3's
/// 21 (which is the Xtensa `ets_isr_source_t` ordinal).
pub const SPI2_INTR_SOURCE_ID: u32 = 19;
const EXTERNAL_CAN_POLL_EVENT: u32 = u32::MAX;
/// Scheduler token whose firing makes the interrupt matrix re-derive this
/// controller's level after a net edge latched an interrupt bit.
const NET_IRQ_TOKEN: u32 = u32::MAX - 1;

const CMD: u64 = 0x00;
const CTRL: u64 = 0x08;
const CLOCK: u64 = 0x0C;
const USER: u64 = 0x10;
const USER1: u64 = 0x14;
const USER2: u64 = 0x18;
const MS_DLEN: u64 = 0x1C;
const MISC: u64 = 0x20;
const DMA_CONF: u64 = 0x30;
const DMA_INT_ENA: u64 = 0x34;
const DMA_INT_CLR: u64 = 0x38;
const DMA_INT_RAW: u64 = 0x3C;
const DMA_INT_ST: u64 = 0x40;
const W0: u64 = 0x98;

// ── Clock mode (bit positions from tests/fixtures/real_world/esp32c3.svd) ───
/// `SPI_USER.SPI_CK_OUT_EDGE` — with CK_IDLE_EDGE this selects mode 0..3.
const USER_CK_OUT_EDGE: u32 = 1 << 9;
/// `SPI_MISC.SPI_CK_IDLE_EDGE` — "1: spi clk line is high when idle" (SVD),
/// i.e. CPOL.
const MISC_CK_IDLE_EDGE: u32 = 1 << 29;
/// `SPI_CTRL.SPI_WR_BIT_ORDER` — "1: LSB first 0: MSB first" for MOSI (SVD).
const CTRL_WR_BIT_ORDER: u32 = 1 << 26;
/// `SPI_W15` (0xD4) — last word of the 16-word data buffer.
const W15: u64 = 0xD4;
const SLAVE: u64 = 0xE0;
const CLK_GATE: u64 = 0xE8;
const DATE: u64 = 0xF0;

/// `SPI_USR` launch bit in `SPI_CMD` (bitpos 24).
const USR_BIT: u32 = 1 << 24;
/// `SPI_UPDATE` config-sync bit in `SPI_CMD` (bitpos 23) — self-clearing;
/// `spi_master` writes it and polls for it to clear before launch.
const UPDATE_BIT: u32 = 1 << 23;
/// `SPI_TRANS_DONE_INT` bit in the `SPI_DMA_INT_*` block (bitpos 12).
pub const TRANS_DONE: u32 = 1 << 12;
/// The 21 architected interrupt bits in the `SPI_DMA_INT_*` block ([20:0]).
const INT_MASK: u32 = 0x001F_FFFF;
/// `SPI_MS_DATA_BITLEN` mask in `SPI_MS_DLEN` (bits[17:0]).
const MS_DATA_BITLEN: u32 = 0x0003_FFFF;
/// `SPI_DMA_AFIFO_RST`/`SPI_BUF_AFIFO_RST`/`SPI_RX_AFIFO_RST` in `DMA_CONF`
/// (bits 31/30/29) — self-clearing FIFO reset strobes.
const AFIFO_RST_BITS: u32 = 0xE000_0000;
/// `SPI_SOFT_RESET` in `SLAVE` (bitpos 27, WT) — self-clearing.
const SOFT_RESET_BIT: u32 = 1 << 27;
/// `SPI_DMA_CONF.DMA_RX_ENA` / `DMA_TX_ENA` (bits 27 / 28): the data phase
/// moves through the GDMA instead of `W0..W15`.
const DMA_RX_ENA: u32 = 1 << 27;
const DMA_TX_ENA: u32 = 1 << 28;
/// `SPI_DMA_CONF.RX_AFIFO_RST` (bit 29) and `BUF_AFIFO_RST` / `DMA_AFIFO_RST`
/// (bits 30 / 31, the transmit side).
const RX_AFIFO_RST: u32 = 1 << 29;
const TX_AFIFO_RST: u32 = (1 << 30) | (1 << 31);

/// One word past the last architected register (`DATE` @ 0xF0).
const NWORDS: usize = 0xF4 / 4;

/// `(reset value, writable-bit mask)` for the architected register at word
/// index `word` (offset `word * 4`), per the ESP32-C3 `spi2.yaml`; `None` = a
/// hole in the register map (reads 0, ignores writes). The writable masks match
/// the S3's same-IP `SPI2` block; the C3-specific reset values (DMA_CONF, DATE)
/// and the missing `DMA_INT_SET` register are the documented deltas.
const fn spec(word: usize) -> Option<(u32, u32)> {
    match (word as u64) * 4 {
        CMD => Some((0x0000_0000, 0x0183_FFFF)),
        0x04 => Some((0x0000_0000, 0xFFFF_FFFF)), // ADDR
        CTRL => Some((0x003C_0000, 0x07BD_C7E8)),
        CLOCK => Some((0x8000_3043, 0x803F_FFFF)),
        USER => Some((0x8000_00C0, 0xFF02_F3F9)),
        USER1 => Some((0xB841_0007, 0xFFFF_00FF)),
        USER2 => Some((0x7800_0000, 0xF800_FFFF)),
        MS_DLEN => Some((0x0000_0000, MS_DATA_BITLEN)),
        MISC => Some((0x0000_003E, 0xE18F_1FFF)),
        0x24 => Some((0x0000_0000, 0x0001_FFFF)), // DIN_MODE
        0x28 => Some((0x0000_0000, 0x0000_FFFF)), // DIN_NUM
        0x2C => Some((0x0000_0000, 0x0000_01FF)), // DOUT_MODE
        DMA_CONF => Some((0x0000_0000, 0xF83C_0000)),
        DMA_INT_ENA => Some((0x0000_0000, INT_MASK)),
        DMA_INT_CLR => Some((0x0000_0000, INT_MASK)), // WO, W1C
        DMA_INT_RAW => Some((0x0000_0000, INT_MASK)), // R/WTC
        DMA_INT_ST => Some((0x0000_0000, 0x0000_0000)), // RO
        W0..=W15 => Some((0x0000_0000, 0xFFFF_FFFF)),
        SLAVE => Some((0x0280_0000, 0x1FC0_0F0F)),
        0xE4 => Some((0x0000_0000, 0xFFFF_FFFF)), // SLAVE1
        CLK_GATE => Some((0x0000_0000, 0x0000_0007)),
        DATE => Some((0x0200_7220, 0x0FFF_FFFF)),
        _ => None,
    }
}

pub struct Esp32c3Spi {
    /// Interrupt-matrix source ID (GP-SPI2 = 19 on the C3).
    source_id: u32,
    /// Register file for the architected map (word-indexed; holes stay 0 and
    /// are never read back — `spec()` gates both directions).
    regs: [u32; NWORDS],
    /// Latched raw interrupt bits (`SPI_DMA_INT_RAW`); W1C via INT_CLR /
    /// write-1-to-clear on INT_RAW itself.
    int_raw: u32,
    /// Devices on this controller's bus: MOSI bytes broadcast to every device,
    /// first non-zero MISO byte wins (single-device labs in practice).
    pub(crate) attached_devices: Vec<Box<dyn SpiDevice>>,
    /// Each attached device's GPIO chip-select level (`Some(low)` = selected),
    /// refreshed by the bus after a write to the port that owns its `cs_pin`.
    /// `None` — never routed, e.g. a pin that is not a GPIO output — leaves the
    /// device on the pass-through path, the behaviour before CS routing.
    gpio_cs: Vec<Option<bool>>,
    /// CPOL/CPHA of the first attached device that opted into edge-accurate
    /// sampling, resolved ONCE at attach time (mirrors the STM32 engine's
    /// `edge_slave`). `None` — no device opted in — leaves the byte-level
    /// transaction path exactly as it was, at exactly its old cost.
    edge_slave: Option<(bool, bool)>,
    /// Edge path only: the (MOSI, MISO) levels left on the pads by the previous
    /// byte, which is what a slave sampling on the very first edge of the next
    /// byte latches.
    edge_hold: (bool, bool),
    /// Bus-published cycle clock (walk-free plan). `Some` once
    /// `SystemBus::push_peripheral`/`add_peripheral` attaches it. Its presence
    /// (under the `event-scheduler` feature) flips the model onto the event
    /// scheduler: the per-cycle walk skips this peripheral and the bus derives
    /// its level-sensitive matrix IRQ from [`Self::matrix_irq_sources`] instead
    /// of the walk's `explicit_irqs`. This controller has NO free-running
    /// counter — `int_raw` is write-armed by the transaction launch — so there
    /// are no scheduled events: the migration is level-export only. `None`
    /// (feature off, a hand-built bus, or the differential's `force_legacy_walk`)
    /// keeps the legacy per-cycle walk. Not serialized — re-attached by the bus.
    clock: Option<CycleClock>,
    /// Narration state for the SCK/MOSI/CS pads the output matrix can route this
    /// controller to. Inert until `SystemBus::wire_esp32c3_spi_pads` binds it;
    /// see [`crate::peripherals::esp_gpspi_wire`], shared with the S3's copy of
    /// this same IP.
    wire: EspSpiWire,
    external_can_poll_scheduled: bool,
    /// The bit-level engine that runs instead of the transaction path while a
    /// line is on a world `gpio_net` ([`crate::peripherals::esp_gpspi_net`]).
    net: crate::peripherals::esp_gpspi_net::GpSpiNet,
    /// Interrupt level last reported through a scheduler event in net mode.
    net_irq: crate::peripherals::esp_gpio_net::IrqLevelWatch,
    /// GDMA coupling (`crate::peripherals::esp_gdma`): bytes the OUT link has
    /// pushed into the transmit FIFO, not yet shifted out.
    dma_tx: std::collections::VecDeque<u8>,
    /// Bytes a DMA_RX_ENA transaction received, waiting for the IN link. The
    /// transaction completes (`USR` clears, `TRANS_DONE`) when the GDMA has
    /// written them to memory ([`Self::gdma_in_delivered`]).
    dma_rx: Option<Vec<u8>>,
}

impl std::fmt::Debug for Esp32c3Spi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Esp32c3Spi(src={}, int_raw=0x{:08x}, int_ena=0x{:08x}, attached={})",
            self.source_id,
            self.int_raw,
            self.reg(DMA_INT_ENA),
            self.attached_devices.len(),
        )
    }
}

impl Esp32c3Spi {
    /// A GP-SPI2 controller instance asserting interrupt-matrix source
    /// `source_id` (19 for the C3 GP-SPI2).
    pub fn new(source_id: u32) -> Self {
        let mut regs = [0u32; NWORDS];
        let mut w = 0;
        while w < NWORDS {
            if let Some((reset, _)) = spec(w) {
                regs[w] = reset;
            }
            w += 1;
        }
        Self {
            source_id,
            regs,
            int_raw: 0,
            attached_devices: Vec::new(),
            gpio_cs: Vec::new(),
            edge_slave: None,
            edge_hold: (false, false),
            clock: None,
            wire: EspSpiWire::default(),
            external_can_poll_scheduled: false,
            net: Default::default(),
            net_irq: Default::default(),
            dma_tx: Default::default(),
            dma_rx: None,
        }
    }

    fn dma_tx_enabled(&self) -> bool {
        self.reg(DMA_CONF) & DMA_TX_ENA != 0
    }

    fn dma_rx_enabled(&self) -> bool {
        self.reg(DMA_CONF) & DMA_RX_ENA != 0
    }

    /// The shared pad-line cell for this controller's SCK/MOSI/CS, created on
    /// first use at bus wiring time.
    ///
    /// ⚠️ Creating the cell turns narration ON. `SystemBus::wire_esp32c3_spi_pads`
    /// resolves the GPIO port FIRST for that reason: a controller owning a cell
    /// no route reaches still buffers every launched transaction, arms a wakeup
    /// per burst, and narrates into a wire nothing reads.
    pub(crate) fn pad_lines_arc(
        &mut self,
    ) -> std::sync::Arc<crate::peripherals::pad_lines::PadLines> {
        let cpol = crate::peripherals::esp_gpspi_wire::framing(self.reg(MISC), self.reg(USER)).cpol;
        // With a MISO line: this controller can be a master or a slave on a
        // world `gpio_net` (`esp_gpspi_net`).
        self.wire.pad_lines_arc_with_miso(cpol)
    }

    /// `true` while the GPIO matrix routes one of this controller's lines to
    /// a pad on a world `gpio_net`: the bit engine owns the wire.
    fn net_mode(&self) -> bool {
        self.wire
            .wire_lines()
            .is_some_and(crate::peripherals::pad_lines::PadLines::any_on_net)
    }

    fn net_now(&self) -> u64 {
        self.clock.as_ref().map_or(0, CycleClock::now)
    }

    /// Run `f` with the net engine, this model as its register host, and the
    /// wire, stamping the wire's reports with `now`.
    fn with_net<R>(
        &mut self,
        now: u64,
        f: impl FnOnce(
            &mut crate::peripherals::esp_gpspi_net::GpSpiNet,
            &mut Self,
            &crate::peripherals::pad_lines::PadLines,
        ) -> R,
    ) -> Option<R> {
        let pads = self.wire.lines_arc()?;
        let mut net = std::mem::take(&mut self.net);
        pads.set_stamp(Some(now));
        let r = f(&mut net, self, &pads);
        pads.set_stamp(None);
        self.net = net;
        Some(r)
    }

    /// Master transactions this controller has completed on a net.
    pub fn net_master_transactions(&self) -> u64 {
        self.net.master_transactions()
    }

    /// Slave transactions this controller has completed on a net.
    pub fn net_slave_transactions(&self) -> u64 {
        self.net.slave_transactions()
    }

    /// Engine cycles per SCK period, from this controller's own `SPI_CLOCK`.
    fn bit_time_cycles(&self) -> Option<u64> {
        crate::peripherals::esp_gpspi_wire::bit_time_cycles(self.reg(CLOCK), CPU_CLOCK_HZ)
    }

    /// Publish a held burst once the wire has carried it. The cycle axis comes
    /// from the bus clock; with none attached (a hand-built test bus) there is no
    /// axis to place a waveform on and nothing is published.
    fn wire_flush(&mut self, force: bool) {
        let Some(now) = self.clock.as_ref().map(|c| c.now()) else {
            return;
        };
        self.wire.flush(now, force);
    }

    /// Test/differential knob: detach the cycle clock, pinning the model to the
    /// legacy per-cycle walk (`uses_scheduler() == false`). Used by the
    /// walk-on-vs-scheduler differential gate to build the reference config from
    /// the same bus assembly (mirrors `Esp32c3I2c::force_legacy_walk`).
    pub fn force_legacy_walk(&mut self) {
        self.clock = None;
    }

    /// Raw device push — does NOT wrap for tracing. The only production caller
    /// is the bus choke point [`crate::bus::SystemBus::attach_spi_device`],
    /// which wraps first.
    pub(crate) fn push_device(&mut self, device: Box<dyn SpiDevice>) {
        // Resolved once, here — the transaction path then tests one `Option`
        // per byte and never asks the device again.
        if self.edge_slave.is_none() {
            if let SpiSampling::Edge { cpol, cpha } = device.sampling() {
                self.edge_slave = Some((cpol, cpha));
            }
        }
        self.attached_devices.push(device);
    }

    /// The clock mode this controller is programmed for, as the shared edge
    /// model consumes it.
    ///
    /// CPOL is `SPI_MISC.CK_IDLE_EDGE` verbatim (the SVD calls it "clk line is
    /// high when idle"). CPHA is not a register bit on this IP, so it is
    /// derived from the pair ESP-IDF writes.
    ///
    /// Checked against the vendored source rather than recalled — ESP-IDF
    /// v5.3.1, `components/hal/esp32c3/include/hal/spi_ll.h:566`,
    /// `spi_ll_master_set_mode` writes (ck_idle_edge, ck_out_edge) =
    /// (0,0) (0,1) (1,1) (1,0) for modes 0..3. Against CPOL = ck_idle_edge that
    /// gives CPHA = 0,1,0,1 — i.e. CPHA = CK_OUT_EDGE XOR CK_IDLE_EDGE, exact
    /// in all four modes. Note mode 3 writes ck_out_edge = 0, so reading
    /// CK_OUT_EDGE as CPHA directly (the obvious guess) is wrong at modes 2
    /// and 3.
    ///
    /// Frames are 8 bits — the size this controller's W-buffer data path
    /// exchanges.
    fn wire_mode(&self) -> WireMode {
        let cpol = self.reg(MISC) & MISC_CK_IDLE_EDGE != 0;
        let ck_out = self.reg(USER) & USER_CK_OUT_EDGE != 0;
        WireMode {
            bits: 8,
            cpol,
            cpha: ck_out != cpol,
            lsb_first: self.reg(CTRL) & CTRL_WR_BIT_ORDER != 0,
        }
    }

    pub fn attached_devices(&self) -> &[Box<dyn SpiDevice>] {
        &self.attached_devices
    }

    /// Mutable counterpart of [`Self::attached_devices`] — see
    /// `Esp32c3I2c::attached_slaves_mut` for why this exists.
    pub fn attached_devices_mut(&mut self) -> &mut [Box<dyn SpiDevice>] {
        &mut self.attached_devices
    }

    fn reg(&self, off: u64) -> u32 {
        let w = (off / 4) as usize;
        if w < NWORDS && spec(w).is_some() {
            self.regs[w]
        } else {
            0
        }
    }

    /// Masked store into an architected register; no-op on holes.
    fn set_reg_masked(&mut self, off: u64, value: u32) {
        let w = (off / 4) as usize;
        if w < NWORDS {
            if let Some((_, wmask)) = spec(w) {
                self.regs[w] = (self.regs[w] & !wmask) | (value & wmask);
            }
        }
    }

    /// Raw store (full word) — used by the transaction engine for the W buffer
    /// and CMD bookkeeping where the mask has already been applied.
    fn set_reg_raw(&mut self, off: u64, value: u32) {
        let w = (off / 4) as usize;
        if w < NWORDS {
            self.regs[w] = value;
        }
    }

    /// INT_ST = INT_RAW & INT_ENA.
    fn int_st(&self) -> u32 {
        self.int_raw & self.reg(DMA_INT_ENA)
    }

    /// Number of bytes in the transfer, from `SPI_MS_DLEN`
    /// (`SPI_MS_DATA_BITLEN` is bits-1). Capped at the 64-byte W buffer.
    fn transfer_bytes(&self) -> usize {
        let bits = (self.reg(MS_DLEN) & MS_DATA_BITLEN) as usize + 1;
        if self.dma_tx_enabled() || self.dma_rx_enabled() {
            // The GDMA data path is not limited to the W buffer.
            return bits.div_ceil(8);
        }
        (bits.div_ceil(8)).min(64)
    }

    /// Exchange one MOSI byte with every attached device; the FIRST non-zero
    /// MISO response wins (per the `SpiDevice` v1 contract). With no device, or
    /// with every device deselected by its GPIO chip select, the line floats
    /// high → 0xFF.
    fn exchange_byte(&mut self, mosi: u8) -> u8 {
        if self.attached_devices.is_empty() {
            return 0xFF;
        }
        // Opt-in: run the byte through the SAME edge model the STM32 bit engine
        // uses. This controller publishes no waveform, so only the two byte
        // transforms apply — what the slave latches off MOSI, and what the
        // controller latches back off MISO — but they are computed from the
        // real edges, not a fudge factor, and a matched mode is a no-op.
        let Some((s_cpol, s_cpha)) = self.edge_slave else {
            let mut winner = 0u8;
            let mut any_selected = false;
            for (index, dev) in self.attached_devices.iter_mut().enumerate() {
                let selected = self.gpio_cs.get(index).copied().flatten() != Some(false);
                if !selected && !dev.clocks_when_deselected() {
                    continue;
                }
                let resp = dev.transfer(mosi);
                if selected {
                    any_selected = true;
                    if winner == 0 {
                        winner = resp;
                    }
                }
            }
            return if any_selected { winner } else { 0xFF };
        };
        let w = self.wire_mode();
        let (prev_mosi, prev_miso) = self.edge_hold;
        let slave_rx = edge_slave_capture(&w, u16::from(mosi), prev_mosi, s_cpol, s_cpha) as u8;
        let mut winner = 0u8;
        let mut any_selected = false;
        for (index, dev) in self.attached_devices.iter_mut().enumerate() {
            let selected = self.gpio_cs.get(index).copied().flatten() != Some(false);
            if !selected && !dev.clocks_when_deselected() {
                continue;
            }
            let resp = dev.transfer(slave_rx);
            if selected {
                any_selected = true;
                if winner == 0 {
                    winner = resp;
                }
            }
        }
        let (halves, master_rx) = edge_miso_wire(&w, u16::from(winner), prev_miso, s_cpol, s_cpha);
        let master_rx = if any_selected { master_rx as u8 } else { 0xFF };
        self.edge_hold = (
            crate::peripherals::spi::frame_bit(&w, u16::from(mosi), w.bits - 1),
            (halves >> (2 * u32::from(w.bits) - 1)) & 1 != 0,
        );
        master_rx
    }

    /// Launch the user transaction on the CPU (W-buffer) data path: shift each
    /// MOSI byte out of `W0..W15` (little-endian within each word) through the
    /// attached devices, write the MISO byte back into the same window, then
    /// clear `USR` and latch `SPI_TRANS_DONE`.
    fn launch_transaction(&mut self) {
        let bytes = self.transfer_bytes();
        // Read the framing and rate ONCE per transaction, before the exchange
        // loop: they are the registers this launch was configured with, and a
        // device callback cannot change them mid-transfer on real silicon.
        let framing = crate::peripherals::esp_gpspi_wire::framing(self.reg(MISC), self.reg(USER));
        let bit_time = self.bit_time_cycles();
        let now = self.clock.as_ref().map_or(0, |c| c.now());
        let (dma_tx, dma_rx) = (self.dma_tx_enabled(), self.dma_rx_enabled());
        let mut received = Vec::new();
        for i in 0..bytes {
            let off = W0 + (i as u64 / 4) * 4;
            let shift = (i % 4) * 8;
            // GDMA: the OUT link's bytes (zeros once it runs dry); else W.
            let mosi = if dma_tx {
                self.dma_tx.pop_front().unwrap_or(0)
            } else {
                ((self.reg(off) >> shift) & 0xFF) as u8
            };
            // Narrate the byte the CPU put on the bus, at the point it goes out
            // — before the MISO response overwrites the W slot it came from.
            self.wire.push(mosi, framing, bit_time, now);
            let miso = self.exchange_byte(mosi);
            if dma_rx {
                received.push(miso);
            } else if i < 64 {
                let word = (self.reg(off) & !(0xFFu32 << shift)) | ((miso as u32) << shift);
                self.set_reg_raw(off, word);
            }
        }
        if dma_rx {
            // Complete once the GDMA IN link has the bytes in memory.
            self.dma_rx = Some(received);
            return;
        }
        // Clear the USR start bit (auto-clear on done) so `!(CMD & USR)` exits.
        let cmd = self.reg(CMD) & !USR_BIT;
        self.set_reg_raw(CMD, cmd);
        // Latch transaction-done.
        self.int_raw |= TRANS_DONE;
    }
}

impl crate::peripherals::esp_gpspi_net::GpSpiHost for Esp32c3Spi {
    fn reg(&self, off: u64) -> u32 {
        Esp32c3Spi::reg(self, off)
    }

    fn set_reg(&mut self, off: u64, value: u32) {
        self.set_reg_raw(off, value);
    }

    fn raise(&mut self, bits: u32) {
        self.int_raw |= bits & INT_MASK;
    }

    fn bit_time(&self) -> Option<u64> {
        self.bit_time_cycles()
    }

    fn dma_tx(&self) -> bool {
        self.dma_tx_enabled()
    }

    fn dma_rx(&self) -> bool {
        self.dma_rx_enabled()
    }

    fn take_dma_tx(&mut self, max: usize) -> Vec<u8> {
        let n = max.min(self.dma_tx.len());
        self.dma_tx.drain(..n).collect()
    }

    fn give_dma_rx(&mut self, bytes: Vec<u8>) {
        self.dma_rx = Some(bytes);
    }
}

impl Peripheral for Esp32c3Spi {
    // ── GDMA coupling (`crate::peripherals::esp_gdma`) ──────────────────────

    /// The GDMA OUT link bound to this controller (`PERI_SEL` = SPI2) pushed
    /// `bytes` into its transmit FIFO.
    fn gdma_out_load(&mut self, bytes: &[u8]) {
        self.dma_tx.extend(bytes);
    }

    /// The bytes a finished DMA_RX_ENA transaction holds for the IN link.
    fn gdma_in_take(&mut self) -> Option<Vec<u8>> {
        self.dma_rx.take()
    }

    /// The IN link has the received bytes in memory: the transaction is
    /// complete.
    fn gdma_in_delivered(&mut self) {
        let cmd = self.reg(CMD) & !USR_BIT;
        self.set_reg_raw(CMD, cmd);
        self.int_raw |= TRANS_DONE;
    }

    fn spi_attached_devices(&self) -> Option<&Vec<Box<dyn crate::peripherals::device::SpiDevice>>> {
        Some(&self.attached_devices)
    }

    fn spi_attached_devices_mut(
        &mut self,
    ) -> Option<&mut Vec<Box<dyn crate::peripherals::device::SpiDevice>>> {
        Some(&mut self.attached_devices)
    }

    fn gpio_chip_select_pins(&self) -> Vec<String> {
        self.attached_devices
            .iter()
            .map(|d| d.cs_pin().to_string())
            .filter(|pin| !pin.is_empty())
            .collect()
    }

    /// Re-read each device's CS pad and deliver the edges that moved, the
    /// same rule as the STM32 and ESP32-S3 routes: `cs_select` when it goes
    /// low, `cs_release` when it leaves low. The stored level also gates
    /// [`Self::exchange_byte`], so a deselected device sees no byte.
    fn sync_gpio_chip_selects(&mut self, bus: &dyn crate::Bus) {
        // `take_spi_devices` can empty the device list behind our back.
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

    /// This controller hosts off-chip SPI devices, so the machine's central
    /// device-time drive fans elapsed µs out to them — the same drive, the same
    /// deltas and the same source the attached I²C slaves get. Phase A of the
    /// YAML device machine: a declarative device must not be able to tell which
    /// bus it hangs off by how much time it is told has passed.
    fn drives_central_device_time(&self) -> bool {
        true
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
        crate::peripherals::esp_gpspi_wire::SPI_NET_LINES
    }

    fn wire_input_edge(&mut self, line: usize, level: bool, cycle: u64) -> bool {
        if !self.net_mode() {
            return false;
        }
        let changed = self
            .with_net(cycle, |net, host, pads| {
                net.on_edge(host, line, level, pads)
            })
            .unwrap_or(false);
        changed || self.net.deadline().is_some()
    }

    fn wire_lines(&self) -> Option<&crate::peripherals::pad_lines::PadLines> {
        self.wire.wire_lines()
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let word = self.read_u32(offset & !3)?;
        Ok(((word >> ((offset & 3) * 8)) & 0xFF) as u8)
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(match offset & !3 {
            DMA_INT_RAW => self.int_raw,
            DMA_INT_ST => self.int_st(),
            // Write-only register reads as zero.
            DMA_INT_CLR => 0,
            o => self.reg(o),
        })
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word_off = offset & !3;
        let shift = (offset & 3) * 8;
        // Read-modify-write the affected word, then re-dispatch through the
        // u32 path so launch/W1C side-effects fire consistently.
        let base = match word_off {
            DMA_INT_RAW => self.int_raw,
            _ => self.reg(word_off),
        };
        let merged = (base & !(0xFFu32 << shift)) | ((value as u32) << shift);
        self.write_u32(word_off, merged)
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        match offset & !3 {
            // WO, W1C: clear latched raw bits where INT_CLR has a 1.
            DMA_INT_CLR => {
                self.int_raw &= !(value & INT_MASK);
            }
            // R/WTC: writing 1s to INT_RAW clears those latched bits.
            DMA_INT_RAW => {
                self.int_raw &= !(value & INT_MASK);
            }
            // INT_ST is read-only; ignore writes.
            DMA_INT_ST => {}
            CMD => {
                self.set_reg_masked(CMD, value);
                // SPI_UPDATE (bit 23) is a self-clearing config-sync strobe.
                let cmd = self.reg(CMD) & !UPDATE_BIT;
                self.set_reg_raw(CMD, cmd);
                if value & USR_BIT != 0 {
                    if self.net_mode() {
                        // On a net the bit engine runs the transaction on the
                        // wire (a master), or the slave waits for the
                        // master's clock with USR set.
                        let now = self.net_now();
                        self.with_net(now, |net, host, pads| net.launch(host, now, pads));
                    } else {
                        self.launch_transaction();
                    }
                }
            }
            DMA_CONF => {
                self.set_reg_masked(DMA_CONF, value);
                // AFIFO reset strobes (bits 29/30/31) self-clear, and empty
                // the FIFO they name: drivers reset them before every
                // transaction, ahead of starting the GDMA links.
                let v = self.reg(DMA_CONF) & !AFIFO_RST_BITS;
                self.set_reg_raw(DMA_CONF, v);
                if value & TX_AFIFO_RST != 0 {
                    self.dma_tx.clear();
                }
                if value & RX_AFIFO_RST != 0 {
                    self.dma_rx = None;
                }
            }
            SLAVE => {
                self.set_reg_masked(SLAVE, value);
                // SPI_SOFT_RESET (bit 27, WT) self-clears.
                let v = self.reg(SLAVE) & !SOFT_RESET_BIT;
                self.set_reg_raw(SLAVE, v);
                if value & SOFT_RESET_BIT != 0 {
                    // Soft-reset returns the launch state machine to idle.
                    let cmd = self.reg(CMD) & !USR_BIT;
                    self.set_reg_raw(CMD, cmd);
                }
            }
            // Everything else: masked store into the architected register;
            // holes ignore writes entirely.
            o => self.set_reg_masked(o, value),
        }
        if self.net_mode() {
            let now = self.net_now();
            self.with_net(now, |net, host, pads| net.apply_drive(host, pads));
        }
        Ok(())
    }

    /// LEGACY per-cycle walk path: re-assert the level interrupt source while
    /// any enabled INT bit is set. In scheduler mode ([`Self::uses_scheduler`]
    /// true) the walk skips this peripheral entirely and the bus re-derives the
    /// level from [`Self::matrix_irq_sources`] instead; this reporter is a pure
    /// no-op on state, so a stray call is harmless.
    fn tick(&mut self) -> PeripheralTickResult {
        // Legacy-walk publication point. Under `event-scheduler` the walk skips
        // this model and the chain in `take_scheduled_events` owns it; without
        // the feature this is where a held burst reaches the pads. Inert — one
        // `is_empty` — on every bus that never routed an SPI pad.
        self.wire_flush(false);
        if self.net.deadline().is_some_and(|d| d <= self.net_now()) {
            let now = self.net_now();
            self.with_net(now, |net, host, pads| net.step(host, now, pads));
        }
        for device in &mut self.attached_devices {
            device.poll_external_bus();
        }
        PeripheralTickResult {
            explicit_irqs: if self.int_st() != 0 {
                Some(vec![self.source_id])
            } else {
                None
            },
            ..PeripheralTickResult::default()
        }
    }

    /// ⚠️ A held narration counts as ACTIVE. This gate decides whether the walk
    /// calls `tick()` at all, and `int_st()` alone goes false the moment
    /// firmware clears TRANS_DONE — which is long before the wire has finished
    /// carrying the burst that transaction launched. Without the second term the
    /// featureless build drops the flush entirely and the pads stay flat.
    fn legacy_tick_active(&self) -> bool {
        self.int_st() != 0
            || self.wire.is_pending()
            || self.net.deadline().is_some()
            || self
                .attached_devices
                .iter()
                .any(|device| device.needs_external_bus_poll())
    }

    fn legacy_tick_dynamic(&self) -> bool {
        true
    }

    /// Walk-free plan: driven by the event scheduler once the bus has attached
    /// its cycle clock (production `push_peripheral`/`add_peripheral` always do,
    /// under the `event-scheduler` feature). The per-cycle walk then skips this
    /// peripheral; its `int_raw` is write-armed by the transaction launch (no
    /// free-running counter), so there is nothing to advance and no event to
    /// schedule — only the level export via `matrix_irq_sources` is needed.
    /// Without a clock (feature off, a hand-built bus, or `force_legacy_walk`)
    /// it stays on the legacy walk so those callers keep the old exact
    /// semantics.
    fn uses_scheduler(&self) -> bool {
        cfg!(feature = "event-scheduler") && self.clock.is_some()
    }

    /// Publish a held burst under the scheduler, where the walk skips this model.
    ///
    /// # Why an event chain and not `needs_legacy_walk() -> true`
    ///
    /// `SystemBus::derive_walk_deletable` is all-or-nothing: one model forcing
    /// the walk back on drops walk-deletion for the WHOLE bus, including every
    /// C3 lab that never routes an SPI pad. This chain costs wakeups only while
    /// a burst is genuinely held — which needs BOTH routed pads and a launched
    /// transaction — and it arms at the exact cycle the wire finishes
    /// (`ready_in`), so a 64-byte burst costs ONE wakeup rather than 100 000.
    /// `uses_scheduler`/`needs_legacy_walk` are deliberately UNCHANGED above.
    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        if self.clock.is_none() {
            return Vec::new();
        }
        let mut events = Vec::new();
        if self.net_mode() {
            let now = self.net_now();
            if let Some(ev) = self.net.take_event(now) {
                events.push(ev);
            }
            // An interrupt bit latched by a net edge: one event per change of
            // the level, so the interrupt matrix re-derives its sources.
            if self.net_irq.take(self.int_st() != 0).is_some() {
                events.push((0, NET_IRQ_TOKEN));
            }
        }
        if self.wire.is_pending() && !self.wire.scheduled {
            let now = self.clock.as_ref().map_or(0, |c| c.now());
            self.wire.arm_seq = self.wire.arm_seq.wrapping_add(1);
            if self.wire.arm_seq == EXTERNAL_CAN_POLL_EVENT {
                self.wire.arm_seq = 0;
            }
            self.wire.scheduled = true;
            events.push((self.wire.ready_in(now), self.wire.arm_seq));
        }
        let has_external_can = self
            .attached_devices
            .iter()
            .any(|device| device.needs_external_bus_poll());
        if self.clock.is_some() && has_external_can && !self.external_can_poll_scheduled {
            self.external_can_poll_scheduled = true;
            events.push((0, EXTERNAL_CAN_POLL_EVENT));
        }
        events
    }

    fn on_event(
        &mut self,
        event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        if event_token == crate::peripherals::esp_gpspi_net::NET_TOKEN {
            let now = _sched.now();
            let next = self
                .with_net(now, |net, host, pads| net.on_event(host, now, pads))
                .flatten();
            return crate::sched::EventResult {
                reschedule_delay: next,
                ..Default::default()
            };
        }
        if event_token == NET_IRQ_TOKEN {
            return crate::sched::EventResult::default();
        }
        if event_token == EXTERNAL_CAN_POLL_EVENT {
            for device in &mut self.attached_devices {
                device.poll_external_bus();
            }
            return crate::sched::EventResult {
                reschedule_delay: Some(1),
                ..Default::default()
            };
        }
        if event_token != self.wire.arm_seq {
            // Stale token from a superseded arm; the live chain owns publication.
            return crate::sched::EventResult::default();
        }
        self.wire_flush(false);
        // A flush that reported LevelsOnly keeps its bytes; `ready_in` is then 0,
        // so `max(1)` retries next cycle and converges as the run grows.
        let now = self.clock.as_ref().map_or(0, |c| c.now());
        let pending = self.wire.is_pending();
        self.wire.scheduled = pending;
        crate::sched::EventResult {
            reschedule_delay: pending.then(|| self.wire.ready_in(now).max(1)),
            ..Default::default()
        }
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    /// C3 interrupt-matrix level: the GP-SPI2 source while any enabled INT bit
    /// is set — the exact condition `tick` pushes on the legacy walk. In
    /// scheduler mode the walk no longer re-emits it, so the bus re-derives the
    /// level from here (`refresh_esp32c3_sched_sources`, polled on the event
    /// path and the walk-tick aggregation) so the level-sensitive IRQ stays
    /// routed and de-asserts the tick after firmware writes INT_CLR.
    fn matrix_irq_sources_into(&self, out: &mut Vec<u32>) {
        if self.int_st() != 0 {
            out.push(self.source_id);
        }
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn for_each_attached_sim_input(
        &mut self,
        f: &mut dyn FnMut(&mut dyn crate::sim_input::SimInput) -> bool,
    ) -> bool {
        for dev in self.attached_devices.iter_mut() {
            if let Some(si) = dev.as_sim_input_mut() {
                if f(si) {
                    return true;
                }
            }
        }
        false
    }

    fn for_each_attached_device(&self, f: &mut dyn FnMut(crate::inspect::AttachedDeviceRef<'_>)) {
        for dev in &self.attached_devices {
            crate::inspect::visit_spi_device(&**dev, f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peripherals::esp_gpspi_wire::esp_gpspi_suite;

    esp_gpspi_suite! {
        ctrl: Esp32c3Spi,
        s_name: s,
        source: SPI2_INTR_SOURCE_ID,
        reset_test: reset_defaults_match_c3_yaml,
        dma_conf_reset: 0x0000_0000,
        date_reset: 0x0200_7220,
        w0_preload: 0x1234_5678,
        w1_preload: 0x0000_0000,
        int_st_pre: {
            assert!(
                !s.legacy_tick_active(),
                "idle level-IRQ SPI must stay out of the legacy tick walk"
            );
            assert!(
                s.legacy_tick_dynamic(),
                "writes that assert/clear INT_ST must refresh tick membership"
            );
        },
        int_st_mid: {
            assert!(s.legacy_tick_active(), "asserted INT_ST needs level ticks");
        },
        int_st_post: {
            assert!(
                !s.legacy_tick_active(),
                "cleared INT_ST can leave tick walk"
            );
        },
    }

    #[test]
    fn spi2_interrupt_source_is_19_not_21() {
        // C3-vs-S3 difference: the C3 routes GP-SPI2 through interrupt-matrix
        // source 19 (SPI_INTR_2_MAP at offset 76 = 4*19), NOT the S3's 21.
        assert_eq!(SPI2_INTR_SOURCE_ID, 19);
    }

    #[test]
    fn config_registers_store_under_write_mask() {
        let mut s = Esp32c3Spi::new(SPI2_INTR_SOURCE_ID);
        // USER1 bits 8..15 are reserved: the 0x58 byte is dropped.
        s.write_u32(USER1, 0x0000_5817).unwrap();
        assert_eq!(s.read_u32(USER1).unwrap(), 0x0000_0017);
        // MS_DLEN is 18 bits wide: upper bits never store.
        s.write_u32(MS_DLEN, 0xFFFF_FFFF).unwrap();
        assert_eq!(s.read_u32(MS_DLEN).unwrap(), MS_DATA_BITLEN);
    }

    #[test]
    fn dma_int_set_offset_is_a_hole_on_c3() {
        // The C3 SVD omits SPI_DMA_INT_SET (0x44); it must NOT round-trip.
        let mut s = Esp32c3Spi::new(SPI2_INTR_SOURCE_ID);
        s.write_u32(0x44, 0xDEAD_BEEF).unwrap();
        assert_eq!(s.read_u32(0x44).unwrap(), 0, "0x44 is a hole on the C3");
    }

    #[test]
    fn full_duplex_routes_mosi_through_attached_device() {
        // A device that returns mosi ^ 0xA5 proves real full-duplex: the MISO
        // bytes written back to W0 are a function of the MOSI bytes shifted out,
        // which a declarative register file could never produce.
        struct Xor(Vec<u8>);
        impl SpiDevice for Xor {
            fn transfer(&mut self, mosi: u8) -> u8 {
                self.0.push(mosi);
                mosi ^ 0xA5
            }
            fn cs_pin(&self) -> &str {
                "GPIO10"
            }
        }
        let mut s = Esp32c3Spi::new(SPI2_INTR_SOURCE_ID);
        s.push_device(Box::new(Xor(Vec::new())));
        // MOSI = 0xEFBE_ADDE little-endian → bytes DE AD BE EF.
        s.write_u32(W0, 0xEFBE_ADDE).unwrap();
        s.write_u32(MS_DLEN, 32 - 1).unwrap();
        s.write_u32(CMD, USR_BIT).unwrap();
        // MISO = each byte ^ 0xA5 → 7B 08 1B 4A, packed little-endian.
        let expect = u32::from_le_bytes([0xDE ^ 0xA5, 0xAD ^ 0xA5, 0xBE ^ 0xA5, 0xEF ^ 0xA5]);
        assert_eq!(s.read_u32(W0).unwrap(), expect, "full-duplex MISO in W0");
    }

    #[test]
    fn trans_done_not_set_before_launch() {
        let s = Esp32c3Spi::new(SPI2_INTR_SOURCE_ID);
        assert_eq!(
            s.read_u32(DMA_INT_RAW).unwrap() & TRANS_DONE,
            0,
            "TRANS_DONE must not be set before USR"
        );
    }

    // ── Opt-in edge (bit-level) slave sampling ────────────────────────────────

    /// Records what the wire delivered; answers a constant, so a corrupted
    /// read-back can only have come from the edge model.
    struct EdgeDev {
        mode: u8,
        opt_in: bool,
        answer: u8,
        rx: Vec<u8>,
    }
    impl SpiDevice for EdgeDev {
        fn sampling(&self) -> SpiSampling {
            if self.opt_in {
                SpiSampling::edge_mode(self.mode)
            } else {
                SpiSampling::Byte
            }
        }
        fn transfer(&mut self, mosi: u8) -> u8 {
            self.rx.push(mosi);
            self.answer
        }
        fn cs_pin(&self) -> &str {
            "GPIO7"
        }
        fn as_any(&self) -> Option<&dyn std::any::Any> {
            Some(self)
        }
    }

    /// Program the controller for `master_mode` the way ESP-IDF's
    /// `spi_ll_master_set_mode` does, clock `bytes` through the W buffer, and
    /// return `(bytes read back, bytes the device received)`.
    fn c3_exchange(dev: EdgeDev, master_mode: u8, bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut s = Esp32c3Spi::new(SPI2_INTR_SOURCE_ID);
        s.push_device(Box::new(dev));
        let (idle, out) = match master_mode {
            0 => (false, false),
            1 => (false, true),
            2 => (true, true),
            _ => (true, false),
        };
        let misc = (s.read_u32(MISC).unwrap() & !MISC_CK_IDLE_EDGE)
            | if idle { MISC_CK_IDLE_EDGE } else { 0 };
        s.write_u32(MISC, misc).unwrap();
        let user = (s.read_u32(USER).unwrap() & !USER_CK_OUT_EDGE)
            | if out { USER_CK_OUT_EDGE } else { 0 };
        s.write_u32(USER, user).unwrap();

        let mut read = Vec::new();
        for &b in bytes {
            s.write_u32(W0, u32::from(b)).unwrap();
            s.write_u32(MS_DLEN, 8 - 1).unwrap();
            s.write_u32(CMD, USR_BIT).unwrap();
            read.push((s.read_u32(W0).unwrap() & 0xFF) as u8);
        }
        let rx = s.attached_devices[0]
            .as_any()
            .unwrap()
            .downcast_ref::<EdgeDev>()
            .unwrap()
            .rx
            .clone();
        (read, rx)
    }

    /// Every matched mode round-trips exactly, both directions — the
    /// non-vacuity guard for the mismatch test below.
    #[test]
    fn c3_edge_slave_round_trips_when_modes_match() {
        for mode in 0..=3u8 {
            let sent = [0xA5u8, 0x3C, 0xFF, 0x01];
            let dev = EdgeDev {
                mode,
                opt_in: true,
                answer: 0xB3,
                rx: Vec::new(),
            };
            let (read, rx) = c3_exchange(dev, mode, &sent);
            assert_eq!(rx, sent.to_vec(), "mode {mode}: device got what was sent");
            assert_eq!(read, vec![0xB3; 4], "mode {mode}: clean read-back");
        }
    }

    /// Controller in mode 0, device strapped mode 1: the device changes MISO on
    /// the very edge the controller latches on, so every byte comes back
    /// shifted — the same corruption the STM32 engine produces, because it is
    /// the same edge model.
    #[test]
    fn c3_edge_slave_mode_mismatch_corrupts_the_read_back() {
        let dev = EdgeDev {
            mode: 1,
            opt_in: true,
            answer: 0xB3,
            rx: Vec::new(),
        };
        let (read, rx) = c3_exchange(dev, 0, &[0xA5, 0xA5]);
        assert_eq!(read[0], 0xB3 >> 1, "first byte sampled a bit late");
        assert_eq!(read[1], 0x80 | (0xB3 >> 1), "the held pad level leads");
        assert_ne!(read[0], 0xB3, "a mode mismatch must NOT read back cleanly");
        assert_eq!(rx, vec![0xA5, 0xA5], "MOSI survives this pairing");
    }

    /// Control arm: the same device model with the opt-in off is untouched by
    /// any mode pairing — the C3 default path is exactly what it was.
    #[test]
    fn c3_byte_level_device_is_untouched_by_a_mode_mismatch() {
        for master_mode in 0..=3u8 {
            for slave_mode in 0..=3u8 {
                let dev = EdgeDev {
                    mode: slave_mode,
                    opt_in: false,
                    answer: 0xB3,
                    rx: Vec::new(),
                };
                let (read, rx) = c3_exchange(dev, master_mode, &[0xA5]);
                assert_eq!(read, vec![0xB3], "byte-level read-back must not change");
                assert_eq!(rx, vec![0xA5], "byte-level delivery must not change");
            }
        }
    }

    /// The mode the controller reports must be the mode ESP-IDF programmed.
    #[test]
    fn c3_wire_mode_decodes_all_four_idf_mode_writes() {
        for (mode, idle, out) in [
            (0u8, false, false),
            (1, false, true),
            (2, true, true),
            (3, true, false),
        ] {
            let mut s = Esp32c3Spi::new(SPI2_INTR_SOURCE_ID);
            let misc = (s.read_u32(MISC).unwrap() & !MISC_CK_IDLE_EDGE)
                | if idle { MISC_CK_IDLE_EDGE } else { 0 };
            s.write_u32(MISC, misc).unwrap();
            let user = (s.read_u32(USER).unwrap() & !USER_CK_OUT_EDGE)
                | if out { USER_CK_OUT_EDGE } else { 0 };
            s.write_u32(USER, user).unwrap();
            let w = s.wire_mode();
            assert_eq!(w.cpol, mode & 0b10 != 0, "mode {mode} CPOL");
            assert_eq!(w.cpha, mode & 0b01 != 0, "mode {mode} CPHA");
        }
    }
}
