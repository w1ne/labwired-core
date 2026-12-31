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
    mask: u32,
}

impl Storage {
    pub fn sytrim1() -> Self {
        let mut reg = Self::new(0xfffc_0fff);
        reg.bytes[..4].copy_from_slice(&0x1fe0_0410_u32.to_le_bytes());
        reg
    }

    pub fn new(mask: u32) -> Self {
        Self {
            bytes: [0; 16],
            mask,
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
        *byte = value & self.mask.to_le_bytes()[offset as usize % 4];
        Ok(())
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        self.bytes.get(offset as usize).copied()
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }
}
