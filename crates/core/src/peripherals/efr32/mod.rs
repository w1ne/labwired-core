// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! Silicon Labs EFR32/EFM32 **Series 2** peripheral models (xG21/xG24/xG26 …).
//!
//! Series 2 is not Series 1 with new base addresses. The register blocks were
//! re-laid-out (the USART case is already documented in
//! [`crate::peripherals::uart`]), every peripheral gained the SET/CLR/TGL
//! alias window (see [`labwired_config::AtomicAliasFlavour`]), and the CMU
//! stopped being a divider tree with enable bits scattered through it and
//! became three flat `CLKEN` registers plus per-peripheral clock selectors.
//! So the Series-0/1 models imported from Renode stay where they are; this
//! module is for the parts whose silicon is genuinely different.
//!
//! Register facts here are taken from the vendor CMSIS device headers
//! (`simplicity_sdk` tag `sisdk-2025.6`,
//! `platform/Device/SiliconLabs/EFR32MG26/Include/`) and from the EFR32xG26
//! Reference Manual rev 1.0. Silicon Labs publishes **no SVD** for this
//! family, so those headers are the authoritative machine-readable source and
//! the reason this chip has no `debug_schema` entries.

pub mod busalloc;
pub mod cmu;
pub mod gpio_exti;
pub mod gpio_head;
pub mod gpio_route;
pub mod iadc;
pub mod msc;
pub mod smu;
pub mod timer;
pub mod usart_route;

/// Common first two registers from SiSDK v2025.6.3, efr32xg24/revA0
/// *_S_register and *_NS_register. Only expose these eight bytes until
/// the individual radio engines have models. EN alone implies no RF activity.
#[derive(Debug, serde::Serialize)]
pub(crate) struct RadioEnable {
    pub version: u32,
    pub enabled: bool,
}

impl crate::Peripheral for RadioEnable {
    fn read(&self, offset: u64) -> crate::SimResult<u8> {
        Ok(match offset {
            0..=3 => self.version.to_le_bytes()[offset as usize],
            4 => self.enabled as u8,
            _ => 0,
        })
    }

    fn write(&mut self, offset: u64, value: u8) -> crate::SimResult<()> {
        if offset == 4 {
            self.enabled = value & 1 != 0;
        }
        Ok(())
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

/// Masked R/W storage for up to four configuration words.
/// The bus owns atomic aliases and both security views.
#[derive(Debug, serde::Serialize)]
pub(crate) struct Storage {
    bytes: [u8; 16],
    masks: [u32; 4],
}

impl Storage {
    pub fn word(reset: u32, mask: u32) -> Self {
        Self::bank([(reset, mask); 4])
    }

    pub fn new(mask: u32) -> Self {
        Self::word(0, mask)
    }

    pub fn bank(words: [(u32, u32); 4]) -> Self {
        let mut bytes = [0; 16];
        for (dst, (reset, _)) in bytes.chunks_exact_mut(4).zip(words) {
            dst.copy_from_slice(&reset.to_le_bytes());
        }
        Self {
            bytes,
            masks: words.map(|(_, mask)| mask),
        }
    }
}

impl crate::Peripheral for Storage {
    fn read(&self, offset: u64) -> crate::SimResult<u8> {
        self.peek(offset)
            .ok_or(crate::SimulationError::MemoryViolation(offset))
    }

    fn write(&mut self, offset: u64, value: u8) -> crate::SimResult<()> {
        let byte = self
            .bytes
            .get_mut(offset as usize)
            .ok_or(crate::SimulationError::MemoryViolation(offset))?;
        let mask = self.masks[offset as usize / 4].to_le_bytes()[offset as usize % 4];
        *byte = (*byte & !mask) | (value & mask);
        Ok(())
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        self.bytes.get(offset as usize).copied()
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

/// MG24/26 DCDC configuration (efr32mg24_dcdc.h and efr32mg26_dcdc.h). Writes synchronize
/// immediately. Converter dynamics, status and interrupts are unmapped.
#[derive(Debug, serde::Serialize)]
pub(crate) struct Dcdc {
    ctrl: u32,
    em01: u32,
    em23: u32,
    pfmx: u32,
    key: u16,
    locked: bool,
}

impl Default for Dcdc {
    fn default() -> Self {
        Self {
            ctrl: 0x100,
            em01: 0x109,
            em23: 0x103,
            pfmx: 0xc0c,
            key: 0,
            locked: false,
        }
    }
}

impl crate::Peripheral for Dcdc {
    fn peek(&self, offset: u64) -> Option<u8> {
        let word = match offset & !3 {
            0 => 2,
            4 => self.ctrl,
            8 => self.em01,
            0x10 => self.em23,
            0x20 => self.pfmx,
            0x34 => 0,
            0x40 => u32::from(self.key),
            0x44 => u32::from(self.locked),
            _ => return None,
        };
        Some(word.to_le_bytes()[offset as usize % 4])
    }

    fn read(&self, offset: u64) -> crate::SimResult<u8> {
        self.peek(offset)
            .ok_or(crate::SimulationError::MemoryViolation(offset))
    }

    fn write(&mut self, offset: u64, value: u8) -> crate::SimResult<()> {
        let (word, writable) = match offset & !3 {
            0 | 0x34 | 0x44 => return Ok(()),
            4 => (&mut self.ctrl, 0x8000_01f1),
            8 => (&mut self.em01, 0x30f),
            0x10 => (&mut self.em23, 0x30f),
            0x20 => (&mut self.pfmx, 0x1f0f),
            0x40 => {
                if offset < 0x42 {
                    let mut bytes = self.key.to_le_bytes();
                    bytes[offset as usize % 4] = value;
                    self.key = u16::from_le_bytes(bytes);
                    self.locked = self.key != 0xabcd;
                }
                return Ok(());
            }
            _ => return Err(crate::SimulationError::MemoryViolation(offset)),
        };
        if !self.locked {
            let shift = (offset % 4) * 8;
            let mask = writable & (0xff_u32 << shift);
            *word = (*word & !mask) | ((u32::from(value) << shift) & mask);
        }
        Ok(())
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }
}
