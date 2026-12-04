// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Pulls configured outside the GPIO block.
//!
//! Kinetis, Renesas RA, i.MX RT and the RP2040/RP2350 keep a pad's pull
//! resistor in a pad-control block, not in the GPIO port: `PORTx_PCRn`
//! (PE/PS), `PmnPFS` (PCR), the IOMUXC `SW_PAD_CTL_PAD_*` registers
//! (PKE/PUE/PUS) and PADS_BANK0 `GPIOn` (PUE/PDE). The GPIO port still
//! owns the pad's [`PinPort`](super::PinPort), so the pull has to reach it:
//! the port names its pad-control block ([`PinPort::pad_control`](super::PinPort::pad_control)),
//! and after every write to that block the bus decodes each pad's pull from
//! the block's registers with [`PadControl::pull`] and hands it to the port
//! ([`PinPort::set_config_pull`](super::PinPort::set_config_pull)),
//! bracketed for push capture like any other pad mutation. The port then
//! reports it in `driver().pull` and folds it into its input register, as for
//! a pull the port keeps itself.

use super::Pull;
use crate::Peripheral;

/// How a pad-control block encodes the pull of one GPIO port's pads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadControl {
    /// NXP Kinetis `PORTx_PCRn` at `4·n` (KW41Z RM, PORT chapter): PE (bit 1)
    /// enables the pull, PS (bit 0) picks up (1) or down (0). The pull acts
    /// on a digital pin only, so MUX (bits 10:8) = 0, the pin disabled /
    /// analog, has none.
    KinetisPcr,
    /// Renesas RA `PmnPFS` at `0x40·m + 4·n` from the PFS base (RA4M1 UM
    /// R01UH0887 §19.2.5): PCR (bit 4) is the input pull-up. RA has no
    /// pull-down.
    RaPfs {
        /// The port number `m` this GPIO port is.
        port: u8,
    },
    /// NXP i.MX RT IOMUXC `SW_PAD_CTL_PAD_*` at `base + 4·n` (IMXRT1060RM,
    /// IOMUXC chapter): a pull acts while PKE (bit 12) and PUE (bit 13) are both set
    /// (PUE clear selects the keeper, which is no pull); PUS (bits 15:14)
    /// 00 is the 100 kΩ pull-down, 01/10/11 the 47k/100k/22k pull-ups.
    /// `base` is the pad-control register of the port's pin 0; the port's
    /// pads must be contiguous in IOMUXC from there (GPIO1 `GPIO_AD_B0_00`,
    /// GPIO2 `GPIO_B0_00`, GPIO4 `GPIO_EMC_00` are; GPIO3 is not).
    ImxrtPadCtl {
        /// Offset of pin 0's `SW_PAD_CTL_PAD` register in the IOMUXC window.
        base: u64,
    },
    /// The same IOMUXC `SW_PAD_CTL_PAD_*` encoding for a port whose pads are
    /// not contiguous in IOMUXC: one offset per pin, [`Self::NO_PAD`] for a
    /// pin with no pad. i.MX RT1060 GPIO3 (and its fast alias GPIO8) is
    /// `GPIO_SD_B1_00..11` (IO00–11), `GPIO_SD_B0_00..05` (IO12–17) and
    /// `GPIO_EMC_32..41` (IO18–27) (IMXRT1060RM, IOMUXC chapter; Teensyduino
    /// `imxrt.h` / `core_pins.h`).
    ImxrtPadTable {
        /// `SW_PAD_CTL_PAD` offset in the IOMUXC window, per pin.
        offsets: [u16; 32],
    },
    /// Raspberry Pi RP2040 / RP2350 PADS_BANK0 `GPIOn` at `4 + 4·n`
    /// (`VOLTAGE_SELECT` sits at 0; RP2040 datasheet §2.19.6.3, RP2350
    /// §9.11.3): PUE (bit 3) pulls up, PDE (bit 2) pulls down, and both set
    /// enables the bus keeper, which holds the last level rather than pulling
    /// to a rail, so it is no pull here.
    RpPadsBank0,
}

impl PadControl {
    /// [`Self::ImxrtPadTable`] entry of a pin that has no pad.
    pub const NO_PAD: u16 = 0xFFFF;

    /// Offset of the register holding `pin`'s pull in the pad-control block,
    /// or `None` for a pin the block has no register for.
    pub fn try_offset(self, pin: u8) -> Option<u64> {
        let n = u64::from(pin);
        match self {
            Self::KinetisPcr => Some(4 * n),
            Self::RaPfs { port } => Some(0x40 * u64::from(port) + 4 * n),
            Self::ImxrtPadCtl { base } => Some(base + 4 * n),
            Self::ImxrtPadTable { offsets } => match offsets.get(usize::from(pin)) {
                Some(&o) if o != Self::NO_PAD => Some(u64::from(o)),
                _ => None,
            },
            Self::RpPadsBank0 => Some(4 + 4 * n),
        }
    }

    /// Offset of the register holding `pin`'s pull in the pad-control block.
    /// A pin with no pad ([`Self::ImxrtPadTable`]) gives `u64::MAX`; use
    /// [`Self::try_offset`] where that matters.
    pub fn offset(self, pin: u8) -> u64 {
        self.try_offset(pin).unwrap_or(u64::MAX)
    }

    /// The pull one register word configures.
    pub fn decode(self, word: u32) -> Pull {
        match self {
            Self::KinetisPcr => {
                if (word >> 8) & 0x7 == 0 || word & 0b10 == 0 {
                    Pull::None
                } else if word & 0b01 != 0 {
                    Pull::Up
                } else {
                    Pull::Down
                }
            }
            Self::RaPfs { .. } => {
                if word & (1 << 4) != 0 {
                    Pull::Up
                } else {
                    Pull::None
                }
            }
            Self::ImxrtPadCtl { .. } | Self::ImxrtPadTable { .. } => {
                let pke = word & (1 << 12) != 0;
                let pue = word & (1 << 13) != 0;
                if !(pke && pue) {
                    Pull::None
                } else if (word >> 14) & 0x3 == 0 {
                    Pull::Down
                } else {
                    Pull::Up
                }
            }
            Self::RpPadsBank0 => match (word & (1 << 3) != 0, word & (1 << 2) != 0) {
                (true, false) => Pull::Up,
                (false, true) => Pull::Down,
                // Neither, or both (the bus keeper).
                _ => Pull::None,
            },
        }
    }

    /// The pin whose output flip-flops a `width`-byte store at `offset` into
    /// the block writes, for blocks that share them with the GPIO port.
    ///
    /// Renesas RA only: `PmnPFS` PODR (bit 0) and PDR (bit 2) are the same
    /// flip-flops as the port's `PCNTR1` PODR/PDR (R01UH0887 §19.2.5), so a
    /// store that covers bits 2:0 of this port's `PmnPFS` word (the word,
    /// its low half, or `PmnPFS_HA` / `PmnPFS_BY`, which alias the low half
    /// and byte) sets them. A store to the upper bytes does not.
    pub fn output_write(self, offset: u64, width: u64) -> Option<u8> {
        let Self::RaPfs { port } = self else {
            return None;
        };
        let word = offset & !3;
        if word / 0x40 != u64::from(port) {
            return None;
        }
        match (offset % 4, width) {
            (0, _) | (2, 2) | (3, 1) => Some(((word % 0x40) / 4) as u8),
            _ => None,
        }
    }

    /// The direction and output level one register word sets: `(PDR, PODR)`.
    /// Only meaningful for a pin [`Self::output_write`] named.
    pub fn decode_output(self, word: u32) -> (bool, bool) {
        (word & (1 << 2) != 0, word & 1 != 0)
    }

    /// The pull `block` (the pad-control peripheral) configures on `pin`. A
    /// register the block cannot read is no pull.
    /// The peripheral function a register word hands the pad to: Renesas RA
    /// `PmnPFS` PMR (bit 16) = 1 selects PSEL (bits 28:24) (R01UH0887
    /// §19.2.5). `None` for a pad the port owns, and for the other blocks.
    pub fn decode_function(self, word: u32) -> Option<u8> {
        match self {
            Self::RaPfs { .. } if word & (1 << 16) != 0 => Some(((word >> 24) & 0x1F) as u8),
            _ => None,
        }
    }

    /// The peripheral function `pin`'s register selects, read from `block`.
    pub fn function(self, block: &dyn Peripheral, pin: u8) -> Option<u8> {
        block
            .read_u32(self.try_offset(pin)?)
            .ok()
            .and_then(|word| self.decode_function(word))
    }

    /// The pull `block` holds for `pin`; no pull for a pin without a pad
    /// register or a register the block cannot read.
    pub fn pull(self, block: &dyn Peripheral, pin: u8) -> Pull {
        let Some(offset) = self.try_offset(pin) else {
            return Pull::None;
        };
        block
            .read_u32(offset)
            .map(|word| self.decode(word))
            .unwrap_or(Pull::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinetis_pcr_needs_pe_and_a_digital_mux() {
        let pcr = PadControl::KinetisPcr;
        assert_eq!(pcr.offset(5), 0x14);
        assert_eq!(pcr.decode(0x0000_0103), Pull::Up, "MUX=1 PE PS");
        assert_eq!(pcr.decode(0x0000_0102), Pull::Down, "MUX=1 PE");
        assert_eq!(pcr.decode(0x0000_0101), Pull::None, "PS without PE");
        assert_eq!(pcr.decode(0x0000_0003), Pull::None, "MUX=0: disabled pin");
        assert_eq!(pcr.decode(0x0000_0005), Pull::None, "KW41Z reset value");
    }

    #[test]
    fn ra_pfs_pcr_is_a_pull_up_only() {
        let pfs = PadControl::RaPfs { port: 1 };
        assert_eq!(pfs.offset(11), 0x40 + 0x2C);
        assert_eq!(pfs.decode(1 << 4), Pull::Up);
        assert_eq!(pfs.decode(1 << 2), Pull::None, "PDR alone");
    }

    #[test]
    fn ra_pfs_low_byte_stores_write_the_port_output() {
        let pfs = PadControl::RaPfs { port: 6 };
        // P600PFS word, its PmnPFS_HA (+2, 16-bit) and PmnPFS_BY (+3, 8-bit).
        assert_eq!(pfs.output_write(0x180, 4), Some(0));
        assert_eq!(pfs.output_write(0x180, 1), Some(0));
        assert_eq!(pfs.output_write(0x182, 2), Some(0));
        assert_eq!(pfs.output_write(0x183, 1), Some(0));
        assert_eq!(pfs.output_write(0x1BC, 4), Some(15), "P615PFS");
        // Upper bytes (PSEL/PMR/ISEL) do not reach PDR/PODR.
        assert_eq!(pfs.output_write(0x181, 1), None);
        assert_eq!(pfs.output_write(0x182, 1), None);
        // Another port's word, and PWPR, are not this port's pins.
        assert_eq!(pfs.output_write(0x140, 4), None);
        assert_eq!(pfs.output_write(0x50C, 1), None);
        assert_eq!(pfs.decode_output(0b101), (true, true));
        assert_eq!(pfs.decode_output(0b100), (true, false));
        assert_eq!(pfs.decode_output(0b001), (false, true));
        assert_eq!(PadControl::KinetisPcr.output_write(0, 4), None);
    }

    #[test]
    fn imxrt_pad_ctl_pull_needs_pke_and_pue() {
        let pad = PadControl::ImxrtPadCtl { base: 0x32C };
        assert_eq!(pad.offset(3), 0x338);
        assert_eq!(pad.decode(0x10B0), Pull::None, "reset: keeper");
        assert_eq!(pad.decode(0x3000), Pull::Down, "PUS 00: 100k down");
        assert_eq!(pad.decode(0x7000), Pull::Up, "PUS 01: 47k up");
        assert_eq!(pad.decode(0xF000), Pull::Up, "PUS 11: 22k up");
        assert_eq!(pad.decode(0xD000), Pull::None, "PUE without PKE");
    }

    #[test]
    fn imxrt_pad_table_maps_each_pin_and_skips_missing_pads() {
        let mut offsets = [PadControl::NO_PAD; 32];
        offsets[12] = 0x3AC; // GPIO3_IO12 = GPIO_SD_B0_00
        offsets[22] = 0x294; // GPIO3_IO22 = GPIO_EMC_36 (Teensy 4.1 D31)
        let pad = PadControl::ImxrtPadTable { offsets };
        assert_eq!(pad.try_offset(12), Some(0x3AC));
        assert_eq!(pad.try_offset(22), Some(0x294));
        assert_eq!(pad.try_offset(28), None, "no pad");
        assert_eq!(pad.try_offset(40), None, "past the port");
        assert_eq!(
            pad.decode(0x3000),
            Pull::Down,
            "same encoding as ImxrtPadCtl"
        );
        assert_eq!(pad.decode(0xB000), Pull::Up);
        assert_eq!(pad.decode(0x10B0), Pull::None);
        assert_eq!(pad.output_write(0x294, 4), None);
        assert_eq!(pad.decode_function(0xFFFF_FFFF), None);
    }

    #[test]
    fn rp_pads_bank0_pue_pde_and_the_keeper() {
        let pads = PadControl::RpPadsBank0;
        assert_eq!(pads.offset(0), 0x04, "VOLTAGE_SELECT is at 0");
        assert_eq!(pads.offset(25), 0x68);
        assert_eq!(pads.decode(0x56), Pull::Down, "RP2040 reset: PDE");
        assert_eq!(pads.decode(0x116), Pull::Down, "RP2350 reset: ISO | PDE");
        assert_eq!(pads.decode(0x5A), Pull::Up, "PUE");
        assert_eq!(pads.decode(0x5E), Pull::None, "PUE | PDE: bus keeper");
        assert_eq!(pads.decode(0x52), Pull::None, "neither");
    }
}
