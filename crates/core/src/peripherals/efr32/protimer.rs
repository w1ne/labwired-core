// SPDX-License-Identifier: MIT

//! Series 2 PROTIMER free-running counters. The input is the board's
//! nominal HFXO. No RTC synchronization or radio scheduling is implied.

use crate::{CycleClock, Peripheral, SimResult, SimulationError};

#[derive(Debug)]
pub(crate) struct ProTimer {
    clock: CycleClock,
    cpu_hz: u64,
    hfxo_hz: u64,
    version: u32,
    enabled: bool,
    ctrl: u32,
    running: bool,
    anchor: u64,
    elapsed: u64,
    top: [u32; 3],
    // SDK PROTIMER_CC_TypeDef. Configuration only, no radio edges generated.
    cc: [[u32; 4]; 8],
    seed: u32,
}

impl ProTimer {
    pub fn new(version: u32, hfxo_hz: u64) -> Self {
        Self {
            clock: CycleClock::default(),
            cpu_hz: hfxo_hz,
            hfxo_hz,
            version,
            enabled: false,
            ctrl: 0,
            running: false,
            anchor: 0,
            elapsed: 0,
            cc: [[0; 4]; 8],
            seed: 0,
            top: [0xffff00, 0xffff, u32::MAX],
        }
    }

    fn cycles(&self) -> u64 {
        if self.running && self.enabled {
            self.elapsed
                .saturating_add(self.clock.now().saturating_sub(self.anchor))
        } else {
            self.elapsed
        }
    }

    fn counters(&self) -> [u32; 3] {
        // PRECNTTOP is inclusive with 8 fractional bits. Derive time
        // from one epoch so repeated polling never loses fractions.
        let ticks = u128::from(self.cycles()) * u128::from(self.hfxo_hz) / u128::from(self.cpu_hz);
        let period = u128::from(self.top[0]) + 256;
        let base = ticks * 256 / period;
        let modulus = u128::from(self.top[1]) + 1;
        [
            (ticks * 256 % period / 256) as u32,
            (base % modulus) as u32,
            (base / modulus % (u128::from(self.top[2]) + 1)) as u32,
        ]
    }
}

impl Peripheral for ProTimer {
    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.anchor = clock.now();
        self.clock = clock;
    }

    fn attach_cpu_hz(&mut self, hz: u64) {
        self.cpu_hz = hz.max(1);
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        let word = match offset & !3 {
            0 => self.version,
            4 => u32::from(self.enabled),
            8 => self.ctrl,
            12 => 0,
            0x14 => u32::from(self.enabled && self.running),
            r @ (0x18 | 0x1c | 0x20) => self.counters()[((r - 0x18) / 4) as usize],
            0x24 => {
                let [pre, base, _] = self.counters();
                (base << 16) | (pre & 0xffff)
            }
            r @ (0x30 | 0x34 | 0x38) => self.top[((r - 0x30) / 4) as usize],
            0x60 => self.seed,
            r @ 0x100..=0x17f => self.cc[((r - 0x100) / 16) as usize][(r % 16 / 4) as usize],
            _ => return None,
        };
        Some(word.to_le_bytes()[offset as usize % 4])
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        self.peek(offset)
            .ok_or(SimulationError::MemoryViolation(offset))
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let (word, mask) = match offset & !3 {
            0 | 0x14 | 0x24 => return Ok(()),
            4 | 12 => {
                if (5..=7).contains(&offset) || (offset % 4 != 0 && value == 0) {
                    return Ok(());
                }
                if offset == 4 || (offset == 12 && matches!(value, 0 | 1 | 4)) {
                    self.elapsed = self.cycles();
                    self.anchor = self.clock.now();
                    if offset == 4 {
                        self.enabled = value & 1 != 0;
                    } else if value != 0 {
                        self.running = value == 1;
                    }
                    return Ok(());
                }
                return Err(SimulationError::MemoryViolation(offset));
            }
            8 => (&mut self.ctrl, 0x3ff3_3336),
            0x30 => (&mut self.top[0], 0xffffff),
            0x34 => (&mut self.top[1], 0xffff),
            0x38 => (&mut self.top[2], u32::MAX),
            0x60 => (&mut self.seed, 0xffff),
            r @ 0x100..=0x17f => {
                let field = (r % 16 / 4) as usize;
                let mask = [0x07e0_7f7f, 0xffff, 0xffff, u32::MAX][field];
                (&mut self.cc[((r - 0x100) / 16) as usize][field], mask)
            }
            _ => return Err(SimulationError::MemoryViolation(offset)),
        };
        let mut bytes = word.to_le_bytes();
        bytes[offset as usize % 4] = value;
        *word = u32::from_le_bytes(bytes) & mask;
        Ok(())
    }
}
