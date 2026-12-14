// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Timed SPI block of the megaAVR: the ATmega640/1280/1281/2560/2561 SPI
//! (Microchip DS2549, "SPI - Serial Peripheral Interface") and the ATmega328PB
//! SPI1 (DS40001906C §23). One register block, one instance per unit.
//!
//! | Register | 2560 SPI | 328PB SPI1 | Bits |
//! |----------|----------|------------|------|
//! | `SPCRn` | 0x4C | 0xAC | SPIE SPE DORD MSTR CPOL CPHA SPR1 SPR0 |
//! | `SPSRn` | 0x4D | 0xAD | SPIF WCOL (read-only), SPI2X |
//! | `SPDRn` | 0x4E | 0xAE | data |
//!
//! SS pads: 2560 SS = PB0; 328PB SS1 = PE2 (SCK1 PC1, MISO1 PC0, MOSI1 PE3).
//! Devices are the byte-level models the 328P reaches: those the CPU owns
//! (unit 0 only) and those left on the bus parking SPI controller, each
//! selected by its own chip-select pin. On the 328PB, SPI0 clocks only the
//! `spi` parking controller and SPI1 only `spi1`.
//!
//! Master mode: writing SPDR shifts the byte out (LSB first with DORD) and
//! the device answers at once; SPIF is set after eight SCK periods, SCK =
//! fosc / {4, 16, 64, 128} for SPR1:0, doubled by SPI2X (2560 Table 21-5,
//! 328PB Table 23-5). The received byte appears in SPDR then. Writing SPDR
//! during a transfer sets WCOL and is ignored. SPIF and WCOL clear by
//! reading SPSR with the flag set and then accessing SPDR, and SPIF also on
//! entry to the unit's vector (2560 vector 25, this core's 328P number 18;
//! 328PB `SPI1_STC` vector 40, `_VECTOR(39)`, word 0x004E). SPSR bits 7..1
//! are read-only.
//!
//! "If SS is configured as an input and is driven low while MSTR is set, MSTR
//! will be cleared, and SPIF in SPSR will become set." The pad is checked at
//! instruction boundaries.
//!
//! The four SPI modes (CPOL/CPHA) are stored in SPCR; the device models are
//! byte-level and exchange the same byte in every mode, so the SCK idle level
//! and sampling edge are not drawn on the pads. Slave mode keeps the byte
//! written to SPDR, but no external master model clocks it. The power
//! reduction bits (2560 PRR0.PRSPI, 328PB PRR1.PRSPI1) do not stop a unit.

use super::{Avr, AvrModel, AVR_IO_MIRROR_BASE};
use crate::{Bus, SimResult};
use std::cell::Cell;

const SPIE: u8 = 1 << 7;
const SPE: u8 = 1 << 6;
const DORD: u8 = 1 << 5;
const MSTR: u8 = 1 << 4;
const SPIF: u8 = 1 << 7;
const WCOL: u8 = 1 << 6;
const SPI2X: u8 = 1 << 0;

/// Where one SPI unit lives: register base, vector, SS pad (`PINx` address
/// and bit; `DDRx` follows `PINx`).
#[derive(Debug, Clone, Copy)]
pub(super) struct SpiCfg {
    base: u16,
    vector: u32,
    pin: u16,
    ss: u8,
}

/// ATmega2560-family SPI, SS = PB0. The vector is this core's 328P number 18
/// (`SPI_STC_vect`), which `mega2560_vector` maps to the 2560's vector 25.
pub(super) const SPI_MEGA: SpiCfg = SpiCfg {
    base: 0x4C,
    vector: 18,
    pin: 0x23,
    ss: 1 << 0,
};
/// ATmega328PB SPI1: `SPI1_STC_vect` (DS40001906C Table 15-1), SS1 = PE2.
pub(super) const SPI1_328PB: SpiCfg = SpiCfg {
    base: 0xAC,
    vector: 40,
    pin: 0x2C,
    ss: 1 << 2,
};

#[derive(Debug)]
pub(super) struct MegaSpi {
    cfg: SpiCfg,
    spcr: u8,
    spsr: u8,
    busy: bool,
    done_at: u64,
    /// Byte the running transfer receives.
    rx: u8,
    /// SPDR as firmware reads it: the last byte received.
    rx_buf: u8,
    /// SPIF/WCOL seen set by the last SPSR read.
    armed: Cell<u8>,
    /// Flags an SPDR access since cleared, applied at the next boundary.
    cleared: Cell<u8>,
}

impl MegaSpi {
    pub(super) fn primary(model: AvrModel) -> Self {
        // SPCR/SPSR/SPDR and SPI_STC are shared. SS is on port B
        // (DS40002071A Fig 1-1, DS40002074A §1, 8059D §12).
        let ss = match model {
            AvrModel::Atmega644p | AvrModel::Atmega1284p => 1 << 4,
            AvrModel::Atmega168 => 1 << 2,
            _ => SPI_MEGA.ss,
        };
        Self::new(SpiCfg { ss, ..SPI_MEGA })
    }

    pub(super) fn new(cfg: SpiCfg) -> Self {
        Self {
            cfg,
            spcr: 0,
            spsr: 0,
            busy: false,
            done_at: 0,
            rx: 0,
            rx_buf: 0,
            armed: Cell::new(0),
            cleared: Cell::new(0),
        }
    }

    fn handles(&self, addr: u16) -> bool {
        (self.cfg.base..=self.cfg.base + 2).contains(&addr)
    }

    /// CPU clocks per SCK period (2560 Table 21-5, 328PB Table 23-5).
    fn div(&self) -> u64 {
        let base = [4u64, 16, 64, 128][usize::from(self.spcr & 3)];
        if self.spsr & SPI2X != 0 {
            base / 2
        } else {
            base
        }
    }

    fn irq(&self) -> bool {
        self.spcr & SPIE != 0 && self.spsr & SPIF != 0
    }

    /// Master mode with SS an input (`io` is the CPU IO file from 0x20).
    fn ss_watched(&self, io: &[u8]) -> bool {
        self.spcr & (SPE | MSTR) == SPE | MSTR
            && io[usize::from(self.cfg.pin + 1 - 0x20)] & self.cfg.ss == 0
    }

    fn active(&self, io: &[u8]) -> bool {
        self.busy || self.cleared.get() != 0 || self.ss_watched(io)
    }

    fn wake_cycles(&self, cycles: u64, io: &[u8]) -> Option<u64> {
        if self.busy {
            Some(self.done_at.saturating_sub(cycles).max(1))
        } else if self.ss_watched(io) {
            // The SS pad may fall on any cycle.
            Some(1)
        } else {
            None
        }
    }

    /// The SPSR-then-SPDR clear, applied now.
    fn apply_clear(&mut self) {
        let c = self.cleared.take();
        self.spsr &= !c;
    }

    /// An SPDR access after an SPSR read that saw SPIF/WCOL clears them.
    fn spdr_accessed(&self) {
        let armed = self.armed.take();
        self.cleared.set(self.cleared.get() | armed);
    }

    fn read(&self, addr: u16) -> u8 {
        match addr - self.cfg.base {
            1 => {
                let v = self.spsr & !self.cleared.get();
                self.armed.set(self.armed.get() | (v & (SPIF | WCOL)));
                v
            }
            2 => {
                self.spdr_accessed();
                self.rx_buf
            }
            _ => self.spcr,
        }
    }

    /// Register write. Returns the wire byte when it starts a master transfer.
    fn write(&mut self, addr: u16, value: u8) -> Option<u8> {
        match addr - self.cfg.base {
            0 => self.spcr = value,
            1 => self.spsr = (self.spsr & (SPIF | WCOL)) | (value & SPI2X),
            _ => {
                self.spdr_accessed();
                self.apply_clear();
                if self.busy {
                    self.spsr |= WCOL;
                } else if self.spcr & (SPE | MSTR) == SPE | MSTR {
                    return Some(if self.spcr & DORD != 0 {
                        value.reverse_bits()
                    } else {
                        value
                    });
                }
                // Slave (or disabled): the byte waits for a master.
            }
        }
        None
    }

    /// Start the transfer whose wire byte `write` returned.
    fn start(&mut self, miso: u8, cycles: u64) {
        self.rx = if self.spcr & DORD != 0 {
            miso.reverse_bits()
        } else {
            miso
        };
        self.busy = true;
        self.done_at = cycles + 8 * self.div();
    }
}

impl Avr {
    /// Indices of the timed units this model has (0 = `mspi`, 1 = `spi1`).
    #[inline]
    fn spi_units(&self) -> &'static [usize] {
        if self.is_mega()
            || matches!(
                self.model,
                AvrModel::Atmega644p | AvrModel::Atmega168 | AvrModel::Atmega1284p
            )
        {
            &[0]
        } else if self.model == AvrModel::Atmega328pb {
            &[1]
        } else {
            &[]
        }
    }

    fn spi_unit(&self, u: usize) -> &MegaSpi {
        if u == 0 {
            &self.mspi
        } else {
            &self.spi1
        }
    }

    fn spi_unit_mut(&mut self, u: usize) -> &mut MegaSpi {
        if u == 0 {
            &mut self.mspi
        } else {
            &mut self.spi1
        }
    }

    /// The timed unit whose registers hold `addr`.
    pub(super) fn mega_spi_at(&self, addr: u16) -> Option<usize> {
        self.spi_units()
            .iter()
            .copied()
            .find(|&u| self.spi_unit(u).handles(addr))
    }

    /// Clock one byte through the bus parking controller(s) of an SPI unit:
    /// on the 328PB, SPI0 owns `spi` and SPI1 owns `spi1`; elsewhere every
    /// parking controller. Returns MISO.
    pub(super) fn clock_parking_spi_unit(&self, bus: &mut dyn Bus, unit: usize, mosi: u8) -> u8 {
        if self.model == AvrModel::Atmega328pb {
            bus.clock_parking_spi_on(["spi", "spi1"][unit], mosi)
        } else {
            bus.clock_parking_spi(mosi)
        }
    }

    /// Clock one byte through every selected device of an SPI unit: those
    /// the CPU owns (unit 0), then the kits on the bus parking SPI
    /// controller. Returns MISO.
    pub(super) fn spi_exchange(&mut self, bus: &mut dyn Bus, unit: usize, mosi: u8) -> u8 {
        self.sync_spi_cs(bus);
        let mut miso = 0u8;
        if unit == 0 {
            // Sample D/C for every device that declares a `dc_source` (same
            // semantics as SystemBus::maybe_latch_dc), generic for any SPI
            // panel with a DC line.
            let sources: Vec<(usize, u64, u8)> = self
                .spi_devices
                .iter()
                .enumerate()
                .filter_map(|(i, d)| d.dc_source().map(|(a, b)| (i, a, b)))
                .collect();
            for (i, addr, bit) in sources {
                let level = bus
                    .read_u32(addr)
                    .map(|v| (v >> bit) & 1 != 0)
                    .unwrap_or(false);
                self.spi_devices[i].set_dc_level(level);
            }
            // Clock selected devices and continuous shift registers. An
            // inactive LOAD may clock DOUT, but it does not select that chain
            // as the source of the controller's MISO byte.
            for dev in &mut self.spi_devices {
                if !dev.is_selected() && !dev.clocks_when_deselected() {
                    continue;
                }
                let resp = dev.transfer(mosi);
                if dev.is_selected() && resp != 0 {
                    miso = resp;
                }
            }
        }
        // Kits left on the parking SPI controller: latch D/C and clock them
        // so inspect / display_artifact still see the panel.
        let bus_miso = self.clock_parking_spi_unit(bus, unit, mosi);
        if bus_miso != 0 {
            miso = bus_miso;
        }
        miso
    }

    fn mega_spi_sync_irq(&mut self, u: usize) {
        let unit = self.spi_unit(u);
        let bit = 1u64 << unit.cfg.vector;
        if unit.irq() {
            self.pending_irq |= bit;
        } else {
            self.pending_irq &= !bit;
        }
    }

    /// Something the boundary poll must look at.
    #[inline]
    pub(super) fn mega_spi_active(&self) -> bool {
        self.spi_units()
            .iter()
            .any(|&u| self.spi_unit(u).active(&self.io))
    }

    /// Instruction-boundary work: transfer completion and the SS mode fault.
    pub(super) fn mega_spi_poll(&mut self, bus: &dyn Bus) {
        let cycles = self.cycles;
        for &u in self.spi_units() {
            let watched = self.spi_unit(u).ss_watched(&self.io);
            let unit = self.spi_unit_mut(u);
            unit.apply_clear();
            if unit.busy && cycles >= unit.done_at {
                unit.busy = false;
                unit.rx_buf = unit.rx;
                unit.spsr |= SPIF;
            }
            if watched {
                let (pin, ss) = (unit.cfg.pin, unit.cfg.ss);
                let external = bus
                    .read_u8(AVR_IO_MIRROR_BASE + u64::from(pin))
                    .unwrap_or(ss);
                if external & ss == 0 {
                    let unit = self.spi_unit_mut(u);
                    unit.spcr &= !MSTR;
                    unit.spsr |= SPIF;
                }
            }
            self.mega_spi_sync_irq(u);
        }
    }

    /// Cycles until a running transfer completes, for the idle skip.
    pub(super) fn mega_spi_wake_cycles(&self) -> Option<u64> {
        self.spi_units()
            .iter()
            .filter_map(|&u| self.spi_unit(u).wake_cycles(self.cycles, &self.io))
            .min()
    }

    /// Entering a unit's vector clears its SPIF.
    pub(super) fn mega_spi_vector_entered(&mut self, vec: u32) {
        for &u in self.spi_units() {
            let unit = self.spi_unit_mut(u);
            if unit.cfg.vector == vec {
                unit.spsr &= !SPIF;
            }
        }
    }

    pub(super) fn mega_spi_read(&self, addr: u16) -> u8 {
        self.mega_spi_at(addr)
            .map_or(0, |u| self.spi_unit(u).read(addr))
    }

    pub(super) fn mega_spi_write(
        &mut self,
        addr: u16,
        value: u8,
        bus: &mut dyn Bus,
    ) -> SimResult<()> {
        let Some(u) = self.mega_spi_at(addr) else {
            return Ok(());
        };
        if let Some(wire) = self.spi_unit_mut(u).write(addr, value) {
            let miso = self.spi_exchange(bus, u, wire);
            let cycles = self.cycles;
            self.spi_unit_mut(u).start(miso, cycles);
        }
        self.mega_spi_sync_irq(u);
        Ok(())
    }

    pub(super) fn mega_spi_reset(&mut self) {
        self.mspi = MegaSpi::primary(self.model);
        self.spi1 = MegaSpi::new(SPI1_328PB);
    }
}
