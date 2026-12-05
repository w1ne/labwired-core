// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Classic ESP32 (LX6) IO_MUX pad-control peripheral.
//!
//! Mapped at `0x3FF4_9000` (TRM §4.11, `configs/peripherals/esp32/io_mux.yaml`).
//! Unlike ESP32-S3, classic ESP32 lays out `IO_MUX_GPIOn_REG` non-linearly across
//! offsets `0x04..=0x90`. GPIO shares the per-pad bank so `FUN_WPU` (bit 8,
//! behind Arduino `INPUT_PULLUP`) and `FUN_WPD` (bit 7, behind `INPUT_PULLDOWN`)
//! affect undriven pad reads — see [`Esp32IoMux::pad_controls`].
//!
//! GPIO34..39 are input-only on classic ESP32 silicon and have no internal
//! pull-up/pull-down circuitry (`FUN_WPU`, `FUN_WPD`, `FUN_DRV` read as 0).

use crate::{Peripheral, SimResult};
use std::sync::{Arc, RwLock};

const PIN_CTRL: u64 = 0x00;
const FIRST_PAD_OFF: u64 = 0x04;
/// Number of classic ESP32 GPIO pad indices (GPIO0..GPIO39).
pub(crate) const PAD_COUNT: usize = 40;
/// `FUN_WPD` — weak pull-down enable, bit 7.
pub(crate) const FUN_WPD: u32 = 1 << 7;
/// `FUN_WPU` — weak pull-up enable, bit 8.
pub(crate) const FUN_WPU: u32 = 1 << 8;
/// Bits unavailable on input-only pads GPIO34..39 (`FUN_WPD | FUN_WPU | FUN_DRV`).
const INPUT_ONLY_FORBIDDEN: u32 = FUN_WPD | FUN_WPU | (0b11 << 10);

/// Mapping from `(word_offset - 0x04) / 4` to GPIO pad index (TRM Table 4-3 /
/// `configs/peripherals/esp32/io_mux.yaml`).
const OFFSET_TO_GPIO: [u8; 36] = [
    36, 37, 38, 39, 34, 35, 32, 33, // 0x04..=0x20
    25, 26, 27, 14, 12, 13, 15, 2, //  0x24..=0x40
    0, 4, 16, 17, 9, 10, 11, 6, //     0x44..=0x60
    7, 8, 5, 18, 19, 20, 21, 22, //    0x64..=0x80
    3, 1, 23, 24, //                   0x84..=0x90
];

/// Per-pad IO_MUX words indexed by GPIO number (0..=39), shared with [`super::gpio::Esp32Gpio`].
pub(crate) type PadControls = Arc<RwLock<[u32; PAD_COUNT]>>;

#[derive(Debug)]
pub struct Esp32IoMux {
    pin_ctrl: u32,
    pads: PadControls,
}

impl Esp32IoMux {
    pub fn new() -> Self {
        Self {
            pin_ctrl: 0,
            pads: Arc::new(RwLock::new([0; PAD_COUNT])),
        }
    }

    /// Share the per-pad control cell with `Esp32Gpio`. `restore` writes through
    /// the same cell so resumed machines retain the link.
    pub(crate) fn pad_controls(&mut self) -> PadControls {
        Arc::clone(&self.pads)
    }

    pub fn pin_func(&self, pin: u8) -> u32 {
        self.pads
            .read()
            .expect("ESP32 IO_MUX pad controls poisoned")
            .get(pin as usize)
            .copied()
            .unwrap_or(0)
    }

    pub fn fun_pull_up(&self, pin: u8) -> bool {
        self.pin_func(pin) & FUN_WPU != 0
    }

    fn pad_index(word_off: u64) -> Option<usize> {
        if word_off < FIRST_PAD_OFF {
            return None;
        }
        let slot = ((word_off - FIRST_PAD_OFF) / 4) as usize;
        OFFSET_TO_GPIO.get(slot).map(|&gpio| gpio as usize)
    }

    fn read_word(&self, word_off: u64) -> u32 {
        if word_off == PIN_CTRL {
            self.pin_ctrl
        } else if let Some(pin) = Self::pad_index(word_off) {
            self.pads
                .read()
                .expect("ESP32 IO_MUX pad controls poisoned")[pin]
        } else {
            0
        }
    }

    fn write_word(&mut self, word_off: u64, value: u32) {
        if word_off == PIN_CTRL {
            self.pin_ctrl = value;
        } else if let Some(pin) = Self::pad_index(word_off) {
            let masked = if pin >= 34 {
                value & !INPUT_ONLY_FORBIDDEN
            } else {
                value
            };
            self.pads
                .write()
                .expect("ESP32 IO_MUX pad controls poisoned")[pin] = masked;
        }
    }
}

impl Default for Esp32IoMux {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct IoMuxSnapshot {
    pin_ctrl: u32,
    #[serde(with = "serde_pads")]
    pads: [u32; PAD_COUNT],
}

mod serde_pads {
    use super::PAD_COUNT;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(pads: &[u32; PAD_COUNT], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(pads.iter())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u32; PAD_COUNT], D::Error> {
        let raw = Vec::<u32>::deserialize(d)?;
        <[u32; PAD_COUNT]>::try_from(raw.as_slice())
            .map_err(|_| serde::de::Error::invalid_length(raw.len(), &"40 ESP32 IO_MUX pad words"))
    }
}

impl Peripheral for Esp32IoMux {
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn legacy_tick_active(&self) -> bool {
        false
    }

    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let word = self.read_word(offset & !3);
        Ok(((word >> ((offset & 3) * 8)) & 0xFF) as u8)
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        let word = self.read_word(offset & !3);
        Some(((word >> ((offset & 3) * 8)) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word_off = offset & !3;
        let shift = (offset & 3) * 8;
        let mut word = self.read_word(word_off);
        word &= !(0xFFu32 << shift);
        word |= (value as u32) << shift;
        self.write_word(word_off, word);
        Ok(())
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if offset & 3 == 0 {
            self.write_word(offset, value);
            Ok(())
        } else {
            for byte in 0..4 {
                self.write(offset + byte, ((value >> (byte * 8)) & 0xFF) as u8)?;
            }
            Ok(())
        }
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::to_value(IoMuxSnapshot {
            pin_ctrl: self.pin_ctrl,
            pads: *self
                .pads
                .read()
                .expect("ESP32 IO_MUX pad controls poisoned"),
        })
        .unwrap_or(serde_json::Value::Null)
    }

    fn restore(&mut self, state: serde_json::Value) -> SimResult<()> {
        if let Ok(snap) = serde_json::from_value::<IoMuxSnapshot>(state) {
            self.pin_ctrl = snap.pin_ctrl;
            *self
                .pads
                .write()
                .expect("ESP32 IO_MUX pad controls poisoned") = snap.pads;
        }
        Ok(())
    }

    fn runtime_snapshot(&self) -> Vec<u8> {
        bincode::serialize(&IoMuxSnapshot {
            pin_ctrl: self.pin_ctrl,
            pads: *self
                .pads
                .read()
                .expect("ESP32 IO_MUX pad controls poisoned"),
        })
        .expect("bincode serialize Esp32IoMux")
    }

    fn restore_runtime_snapshot(&mut self, bytes: &[u8]) -> SimResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let snap: IoMuxSnapshot = bincode::deserialize(bytes).map_err(|error| {
            crate::SimulationError::NotImplemented(format!("Esp32IoMux snapshot decode: {error}"))
        })?;
        self.pin_ctrl = snap.pin_ctrl;
        *self
            .pads
            .write()
            .expect("ESP32 IO_MUX pad controls poisoned") = snap.pads;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpio21_and_gpio22_map_to_trm_offsets() {
        let mut mux = Esp32IoMux::new();
        mux.write_u32(0x7C, FUN_WPU | (1 << 9)).unwrap();
        mux.write_u32(0x80, FUN_WPU | (1 << 9)).unwrap();
        assert!(mux.fun_pull_up(21));
        assert!(mux.fun_pull_up(22));
        assert!(!mux.fun_pull_up(20));
    }

    #[test]
    fn input_only_gpio34_to_39_ignore_internal_pulls() {
        let mut mux = Esp32IoMux::new();
        // GPIO36 = 0x04, GPIO34 = 0x14
        mux.write_u32(0x04, FUN_WPU | FUN_WPD | (1 << 9)).unwrap();
        mux.write_u32(0x14, FUN_WPU | FUN_WPD | (1 << 9)).unwrap();
        assert!(!mux.fun_pull_up(36));
        assert!(!mux.fun_pull_up(34));
        assert_eq!(mux.pin_func(36) & (1 << 9), 1 << 9);
    }
}
