// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! The EFR32 Series-2 / Series-3 **GPIO block head** — the words of
//! `GPIO_TypeDef` that sit below the four `GPIO_PORT_TypeDef` structs at +0x30.
//!
//! # Register map
//!
//! Walked from `GPIO_TypeDef` in `efr32mg24_gpio.h`, `efr32mg26_gpio.h` and
//! `simg301_gpio.h` (`simplicity_sdk` tag `sisdk-2025.6`), which agree on it:
//!
//! * `+0x00` `IPVERSION` — `__IM`, read-only. `_GPIO_IPVERSION_RESETVALUE` is
//!   3 on MG24, 7 on MG26 (also read over SWD on a BRD2709A) and 8 on SiMG301.
//! * `+0x04..+0x2C` `RESERVED0[11]`.
//!
//! # What is modelled, and what is NOT
//!
//! `IPVERSION` is an identification constant on silicon, so it is a constant
//! here: the part's value is set from the descriptor's `ipversion`, and
//! firmware writes do not change it. The reserved words read 0 and ignore
//! writes, as a struct-wide memset on the die does no harm. This replaces a
//! generic `StubPeripheral` whose behaviour was the same but undocumented.
//!
//! A test of this window can only show that the descriptor value reaches the
//! bus. It is not behavioural evidence for the GPIO block. Port behaviour
//! (MODE, DOUT, DIN) is in [`crate::peripherals::gpio`]. `GPIO_LOCK` and
//! `GPIOLOCKSTATUS` (+0x300/+0x310) are outside this window and are NOT
//! modelled: the port configuration registers do not lock.

use crate::SimResult;

/// `GPIO_IPVERSION` offset in `GPIO_TypeDef`.
const OFF_IPVERSION: u64 = 0x000;

/// MG26 `_GPIO_IPVERSION_RESETVALUE`, the default when the descriptor gives
/// no `ipversion`.
const MG26_IPVERSION: u32 = 0x0000_0007;

/// The GPIO block head of an EFR32 Series-2 or SiXG301 part.
#[derive(Debug, serde::Serialize)]
pub struct Efr32s2GpioHead {
    ipversion: u32,
}

impl Default for Efr32s2GpioHead {
    fn default() -> Self {
        Self {
            ipversion: MG26_IPVERSION,
        }
    }
}

impl Efr32s2GpioHead {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the MG26 `IPVERSION` (7) with another part's header value.
    pub fn set_ipversion(&mut self, value: u32) {
        self.ipversion = value;
    }

    /// Word read. Only `IPVERSION` is a register; reserved words read 0.
    pub fn read_word(&self, offset: u64) -> u32 {
        if offset == OFF_IPVERSION {
            self.ipversion
        } else {
            0
        }
    }
}

impl crate::Peripheral for Efr32s2GpioHead {
    fn read(&self, offset: u64) -> SimResult<u8> {
        let word = self.read_word(offset & !3);
        Ok(((word >> ((offset % 4) * 8)) & 0xFF) as u8)
    }

    /// `IPVERSION` is `__IM` and the rest of the window is reserved, so every
    /// store is dropped.
    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_word(offset))
    }

    fn write_u32(&mut self, _offset: u64, _value: u32) -> SimResult<()> {
        Ok(())
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn legacy_tick_active(&self) -> bool {
        false
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Peripheral;

    #[test]
    fn ipversion_defaults_to_mg26_and_takes_the_part_value() {
        assert_eq!(Efr32s2GpioHead::new().read_word(OFF_IPVERSION), 7);
        let mut head = Efr32s2GpioHead::new();
        head.set_ipversion(8);
        assert_eq!(head.read_word(OFF_IPVERSION), 8, "SiMG301 header value");
    }

    #[test]
    fn ipversion_is_read_only_and_reserved_words_are_raz_wi() {
        let mut head = Efr32s2GpioHead::new();
        head.set_ipversion(3);
        head.write_u32(OFF_IPVERSION, 0xFFFF_FFFF).unwrap();
        head.write(OFF_IPVERSION, 0x55).unwrap();
        assert_eq!(head.read_u32(OFF_IPVERSION).unwrap(), 3);
        for offset in (0x04..0x30).step_by(4) {
            head.write_u32(offset, 0xA5A5_A5A5).unwrap();
            assert_eq!(head.read_u32(offset).unwrap(), 0, "reserved +{offset:#x}");
        }
    }

    #[test]
    fn byte_reads_split_the_word() {
        let mut head = Efr32s2GpioHead::new();
        head.set_ipversion(0x0102_0304);
        let bytes: Vec<u8> = (0..4).map(|i| head.read(i).unwrap()).collect();
        assert_eq!(bytes, [0x04, 0x03, 0x02, 0x01]);
    }
}
