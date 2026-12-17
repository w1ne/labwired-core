// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Classic AVR TWI (I²C) master: one register block, any number of instances.
//!
//! | Register | TWI0 | TWI1 (328PB) | Bits |
//! |----------|------|--------------|------|
//! | `TWBRn`  | 0xB8 | 0xD8 | bit rate |
//! | `TWSRn`  | 0xB9 | 0xD9 | TWS7..3 (read-only), TWPS1:0 |
//! | `TWARn`  | 0xBA | 0xDA | TWA6..0, TWGCE |
//! | `TWDRn`  | 0xBB | 0xDB | data |
//! | `TWCRn`  | 0xBC | 0xDC | TWINT TWEA TWSTA TWSTO TWWC TWEN - TWIE |
//! | `TWAMRn` | 0xBD (644P, 1284P, 168) | 0xDD | TWAM6..0 |
//!
//! The ATmega328PB has two identical instances (DS40001906C §26.1, register
//! summary §36); TWI1 raises vector 41 (`TWI1_vect`, Table 15-1). Every bus
//! event completes at once: writing TWCR with TWINT set runs START, SLA+R/W,
//! a data byte or STOP against the attached slaves and latches the
//! `TW_STATUS` code, so Arduino's interrupt-driven `twi.c` advances. Slave
//! mode, arbitration and TWWC are not modelled. The TWAMR mask is stored
//! only; it acts in slave mode.

use crate::peripherals::i2c::I2cDevice;

/// `TWI_vect` in this core's 328P numbering (`_VECTOR(24)`, PC 0x60).
pub(super) const VEC_TWI0: u32 = 25;
/// ATmega328PB `TWI1_vect` (`_VECTOR(40)`, word 0x0050), DS40001906C Table 15-1.
pub(super) const VEC_TWI1: u32 = 41;
/// First data-space address of the ATmega328PB TWI1 block (`TWBR1`).
pub(super) const TWI1_BASE: u16 = 0xD8;

// TWCR bits.
const TWINT: u8 = 1 << 7;
const TWEA: u8 = 1 << 6;
const TWSTA: u8 = 1 << 5;
const TWSTO: u8 = 1 << 4;
const TWEN: u8 = 1 << 2;
const TWIE: u8 = 1 << 0;

// TW_STATUS codes (TWSR & 0xF8).
const TW_START: u8 = 0x08;
const TW_REP_START: u8 = 0x10;
const TW_MT_SLA_ACK: u8 = 0x18;
const TW_MT_SLA_NACK: u8 = 0x20;
const TW_MT_DATA_ACK: u8 = 0x28;
const TW_MT_DATA_NACK: u8 = 0x30;
const TW_MR_SLA_ACK: u8 = 0x40;
const TW_MR_SLA_NACK: u8 = 0x48;
const TW_MR_DATA_ACK: u8 = 0x50;
const TW_MR_DATA_NACK: u8 = 0x58;
const TW_NO_INFO: u8 = 0xF8;

/// Master phase after a completed bus event (status already latched).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    /// START/REP_START sent; next TWDR is SLA+R/W.
    Started,
    /// Master transmitter (write).
    Mt,
    /// Master receiver (read).
    Mr,
}

/// One TWI register block. The slaves live with the owner so the CPU-held
/// device list stays visible to inspect and sim-input discovery.
#[derive(Debug, Clone)]
pub(super) struct Twi {
    pub(super) twbr: u8,
    pub(super) twsr: u8,
    pub(super) twar: u8,
    pub(super) twdr: u8,
    pub(super) twcr: u8,
    twamr: u8,
    phase: Phase,
    slave: Option<usize>,
}

impl Default for Twi {
    fn default() -> Self {
        Self {
            twbr: 0,
            twsr: TW_NO_INFO, // no-info status with prescaler 0
            twar: 0xfe,       // DS40002071A §18.9.5, DS40002074A §22.9.5
            twdr: 0xFF,
            twcr: 0,
            twamr: 0,
            phase: Phase::Idle,
            slave: None,
        }
    }
}

impl Twi {
    /// TWINT stays set through vector entry, until firmware writes one.
    pub(super) fn requesting(&self) -> bool {
        self.twcr & (TWIE | TWINT) == TWIE | TWINT
    }

    /// Register at `offset` from `TWBRn` (0 = TWBR .. 5 = TWAMR).
    pub(super) fn read(&self, offset: u16) -> u8 {
        match offset {
            0 => self.twbr,
            1 => self.twsr,
            2 => self.twar,
            3 => self.twdr,
            4 => self.twcr,
            _ => self.twamr,
        }
    }

    /// Write the register at `offset` from `TWBRn`. A TWCR write returns
    /// the new interrupt level, including when only TWIE changed.
    pub(super) fn write(
        &mut self,
        offset: u16,
        value: u8,
        slaves: &mut [Box<dyn I2cDevice>],
    ) -> bool {
        match offset {
            0 => self.twbr = value,
            // Only prescaler bits [1:0] are writable; status is read-only.
            1 => self.twsr = (self.twsr & 0xF8) | (value & 0x03),
            2 => self.twar = value,
            3 => self.twdr = value,
            4 => return self.write_cr(value, slaves),
            _ => self.twamr = value & 0xFE,
        }
        false
    }

    fn status(&mut self, code: u8) {
        self.twsr = (self.twsr & 0x03) | code;
    }

    /// Write TWCR: writing 1 to TWINT clears it and starts the next TWI step
    /// (START / SLA / DATA / STOP). Completes immediately and re-asserts TWINT
    /// (except pure STOP).
    fn write_cr(&mut self, value: u8, slaves: &mut [Box<dyn I2cDevice>]) -> bool {
        let ie = value & TWIE != 0;
        let ack = value & TWEA != 0;
        let pending = self.twcr & TWINT;
        self.twcr = value & (TWEN | TWIE | TWEA);

        if value & TWEN == 0 {
            self.phase = Phase::Idle;
            self.slave = None;
            return false;
        }
        if value & TWINT == 0 {
            // Changing TWIE alone neither clears TWINT nor starts a transfer.
            self.twcr |= pending;
            return self.requesting();
        }

        if value & TWSTO != 0 {
            if let Some(idx) = self.slave {
                slaves[idx].stop();
            }
            self.phase = Phase::Idle;
            self.slave = None;
            self.status(TW_NO_INFO);
            // STOP auto-clears TWSTO; TWINT is not set after STOP.
            return false;
        }

        if value & TWSTA != 0 {
            let code = if self.phase == Phase::Idle {
                TW_START
            } else {
                TW_REP_START
            };
            self.status(code);
            self.phase = Phase::Started;
        } else {
            match self.phase {
                // Spurious TWINT clear with no START — no-info.
                Phase::Idle => self.status(TW_NO_INFO),
                Phase::Started => {
                    let addr7 = self.twdr >> 1;
                    let is_read = self.twdr & 1 != 0;
                    match slaves.iter().position(|s| s.address() == addr7) {
                        Some(idx) => {
                            self.slave = Some(idx);
                            // Every other master calls `I2cDevice::start` when
                            // the address ACKs. Skipping it left the device's
                            // read latch pointing at the previous register, so
                            // the next word came back `0xFF`.
                            slaves[idx].start();
                            if is_read {
                                self.phase = Phase::Mr;
                                self.status(TW_MR_SLA_ACK);
                            } else {
                                self.phase = Phase::Mt;
                                self.status(TW_MT_SLA_ACK);
                            }
                        }
                        None => {
                            self.slave = None;
                            self.phase = Phase::Idle;
                            self.status(if is_read {
                                TW_MR_SLA_NACK
                            } else {
                                TW_MT_SLA_NACK
                            });
                        }
                    }
                }
                Phase::Mt => match self.slave {
                    Some(idx) => {
                        slaves[idx].write(self.twdr);
                        self.status(TW_MT_DATA_ACK);
                    }
                    None => self.status(TW_MT_DATA_NACK),
                },
                Phase::Mr => match self.slave {
                    Some(idx) => {
                        self.twdr = slaves[idx].read();
                        self.status(if ack { TW_MR_DATA_ACK } else { TW_MR_DATA_NACK });
                    }
                    None => {
                        self.twdr = 0xFF;
                        self.status(TW_MR_DATA_NACK);
                    }
                },
            }
        }

        self.twcr |= TWINT;
        ie
    }
}
