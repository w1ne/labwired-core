// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Per-core Xtensa configuration: the facts `core-isa.h` fixes for one
//! hardware build of the processor.
//!
//! One executor runs every Xtensa core this engine models. The instruction set
//! of the ESP32 LX6, the ESP32-S2/S3 LX7 and the ESP8266 LX106 is the same
//! base ISA plus options; code compiled for a core never emits an option that
//! core lacks, so a superset executor is correct for all of them. What is NOT a
//! superset is the exception and interrupt configuration, which differs per
//! build and which firmware cannot work around:
//!
//! | item                     | ESP32 LX6/LX7 | ESP8266 LX106 |
//! |--------------------------|---------------|---------------|
//! | `XCHAL_KERNEL_VECOFS`    | `0x300`       | `0x30`        |
//! | `XCHAL_USER_VECOFS`      | `0x340`       | `0x50`        |
//! | level-2 vector           | `0x180`       | `0x10` (debug)|
//! | level-3 vector           | `0x1C0`       | `0x20` (NMI)  |
//! | `XCHAL_INTn_LEVEL`       | 1..7 mixed    | 0..13 = 1, 14 = 3 |
//! | external edge interrupts | none modelled | 8..13         |
//!
//! Sources: the ESP32-S3 values are quoted at `IRQ_VECTOR_OFFSETS` /
//! `IRQ_LEVELS` in the parent module; the LX106 values are
//! `xtensa-lx106-elf/include/xtensa/config/core-isa.h` (`XCHAL_*_VECOFS`,
//! `XCHAL_INTn_LEVEL`, `XCHAL_INTTYPE_MASK_EXTERN_EDGE = 0x3F00`).
//!
//! An ESP8266 with the ESP32 table vectored every level-1 interrupt to
//! `VECBASE + 0x340`, past the end of the SDK's vector page, and treated
//! `INT14` (the NMI) as a level-7 interrupt.

/// Exception and interrupt configuration of one Xtensa core build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XtensaCoreProfile {
    /// `XCHAL_KERNEL_VECOFS`: general exceptions and level-1 interrupts taken
    /// with `PS.UM = 0`.
    pub kernel_vector_offset: u32,
    /// `XCHAL_USER_VECOFS`: the same, taken with `PS.UM = 1`.
    pub user_vector_offset: u32,
    /// `XCHAL_INTLEVELn_VECOFS` for levels 2..7 (index = level; 0 and 1 are
    /// unused because level 1 uses the kernel/user vectors).
    pub level_vector_offsets: [u32; 8],
    /// `XCHAL_INTn_LEVEL` for each of the 32 interrupt bits.
    pub irq_levels: [u8; 32],
    /// `XCHAL_INTTYPE_MASK_EXTERN_EDGE`: external interrupts the core latches
    /// on a rising edge into `INTERRUPT`, where they stay until `INTCLEAR`.
    /// Level-type lines are sampled live instead.
    pub edge_irq_mask: u32,
}

impl XtensaCoreProfile {
    /// ESP32 / ESP32-S2 / ESP32-S3: the table the executor always used.
    pub const ESP32: Self = Self {
        kernel_vector_offset: super::KERNEL_VECTOR_OFFSET,
        user_vector_offset: 0x340,
        level_vector_offsets: super::IRQ_VECTOR_OFFSETS,
        irq_levels: super::IRQ_LEVELS,
        edge_irq_mask: 0,
    };

    /// ESP8266EX LX106 (`core-isa.h` of the `xtensa-lx106-elf` toolchain).
    pub const LX106: Self = Self {
        kernel_vector_offset: 0x30,
        user_vector_offset: 0x50,
        // Level 2 is the debug level (XCHAL_DEBUGLEVEL = 2, vector 0x10);
        // level 3 is the NMI (XCHAL_NMILEVEL = 3, vector 0x20). There are no
        // levels above 3 on this core.
        level_vector_offsets: [0x000, 0x000, 0x010, 0x020, 0x020, 0x020, 0x020, 0x020],
        irq_levels: [
            1, 1, 1, 1, 1, 1, 1, 1, // 0-7
            1, 1, 1, 1, 1, 1, 3, 0, // 8-15: INT14 is the NMI
            0, 0, 0, 0, 0, 0, 0, 0, // 16-23: not configured
            0, 0, 0, 0, 0, 0, 0, 0, // 24-31: not configured
        ],
        edge_irq_mask: 0x0000_3F00,
    };

    /// Highest level among the set bits of `pending`, `None` when no set bit
    /// has a configured level.
    #[inline]
    pub fn highest_level(&self, pending: u32) -> Option<u8> {
        (0u8..32)
            .filter(|&bit| (pending >> bit) & 1 == 1)
            .map(|bit| self.irq_levels[bit as usize])
            .filter(|&level| level > 0)
            .max()
    }
}

#[cfg(test)]
mod tests {
    use super::XtensaCoreProfile;

    #[test]
    fn esp32_profile_is_the_historic_table() {
        let p = XtensaCoreProfile::ESP32;
        assert_eq!(p.kernel_vector_offset, 0x300);
        assert_eq!(p.user_vector_offset, 0x340);
        assert_eq!(p.irq_levels[14], 7);
        assert_eq!(p.edge_irq_mask, 0);
    }

    #[test]
    fn lx106_profile_matches_core_isa() {
        let p = XtensaCoreProfile::LX106;
        assert_eq!(p.kernel_vector_offset, 0x30);
        assert_eq!(p.user_vector_offset, 0x50);
        assert_eq!(p.level_vector_offsets[3], 0x20, "NMI vector");
        assert_eq!(p.highest_level(1 << 14), Some(3));
        assert_eq!(p.highest_level(1 << 10 | 1 << 5), Some(1));
        assert_eq!(p.highest_level(1 << 20), None, "unconfigured bit");
        assert_eq!(p.edge_irq_mask, 0x3F00);
    }
}
