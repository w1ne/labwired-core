// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! TWAI (Two-Wire Automotive Interface, a.k.a. CAN) controller — ESP32-classic.
//!
//! ESP32 TRM v4.6 §27 "TWAI Controller". The IP is the Bosch / NXP SJA1000
//! core in PeliCAN mode, the same register file as the S2/S3/C3/C6 TWAI, so
//! the model is the shared one in [`crate::peripherals::esp32s3::twai`]
//! built with [`Esp32Twai::new_esp32`]. The classic differences it carries:
//!
//!   * BUS_TIMING_0.BAUD_PRESC is bits[5:0];
//!   * INTERRUPT_ENABLE bit 4 is BRP_DIV (ESP32 rev 2+), which doubles the
//!     prescaler: `brp = 2 × (BAUD_PRESC + 1) × (BRP_DIV ? 2 : 1)`.
//!
//! The register offsets are the SJA1000 PeliCAN map at 32-bit spacing
//! (`soc/esp32/include/soc/twai_struct.h`, SVD TWAI0): ERR_WARNING_LIMIT
//! 0x34, RX_ERR_CNT 0x38, TX_ERR_CNT 0x3C, RX_MESSAGE_CNT 0x74,
//! CLOCK_DIVIDER 0x7C. Base address 0x3FF6_B000, interrupt source
//! ETS_CAN_INTR_SOURCE = 45 (DPORT PRO_CAN_INT_MAP at 0x1B8).

pub use crate::peripherals::esp32s3::twai::Esp32s3Twai as Esp32Twai;

/// `ETS_CAN_INTR_SOURCE` (`soc/esp32/include/soc/soc.h`; `PRO_CAN_INT_MAP` at
/// `DPORT_PRO_MAC_INTR_MAP_REG` `0x104` + `45 * 4` = `0x1B8`).
pub const ETS_CAN_INTR_SOURCE: u32 = 45;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Peripheral;

    // Register offsets (byte addresses; each is a 32-bit word). TRM v4.6 §27.5.
    const REG_MODE: u64 = 0x00;
    const REG_CMD: u64 = 0x04;
    const REG_STATUS: u64 = 0x08;
    const REG_INT_ENA: u64 = 0x10;
    const REG_BUS_TIMING_0: u64 = 0x18;
    const REG_BUS_TIMING_1: u64 = 0x1C;
    const REG_ERR_WARNING_LIMIT: u64 = 0x34;

    const MODE_RESET: u32 = 1 << 0;
    const CMD_TX_REQ: u32 = 1 << 0;
    const CMD_RELEASE_RX_BUF: u32 = 1 << 2;
    const CMD_SELF_RX: u32 = 1 << 4;
    const STATUS_RX_BUF: u32 = 1 << 0;
    const STATUS_TX_BUF: u32 = 1 << 2;
    const STATUS_TX_COMPLETE: u32 = 1 << 3;
    const INT_RX: u32 = 1 << 0;
    const INT_TX: u32 = 1 << 1;

    fn new() -> Esp32Twai {
        Esp32Twai::new_esp32(ETS_CAN_INTR_SOURCE)
    }

    fn write32(t: &mut Esp32Twai, off: u64, value: u32) {
        t.write_u32(off, value).unwrap();
    }

    fn read32(t: &Esp32Twai, off: u64) -> u32 {
        t.read_u32(off).unwrap()
    }

    #[test]
    fn resets_into_reset_mode_with_tx_released() {
        let t = new();
        assert_eq!(read32(&t, REG_MODE) & MODE_RESET, MODE_RESET);
        let status = read32(&t, REG_STATUS);
        assert_eq!(status & STATUS_TX_BUF, STATUS_TX_BUF);
        assert_eq!(status & STATUS_TX_COMPLETE, STATUS_TX_COMPLETE);
        assert_eq!(status & STATUS_RX_BUF, 0);
        // SJA1000 error-warning-limit reset value.
        assert_eq!(read32(&t, REG_ERR_WARNING_LIMIT) & 0xFF, 0x60);
    }

    #[test]
    fn leaving_reset_mode_round_trips() {
        let mut t = new();
        // esp-idf clears RESET_MODE to enter operating mode and reads it back.
        write32(&mut t, REG_MODE, 0x00);
        assert_eq!(read32(&t, REG_MODE) & MODE_RESET, 0);
    }

    #[test]
    fn bus_timing_only_writable_in_reset_mode() {
        let mut t = new();
        // In reset mode, bus timing accepts the value.
        write32(&mut t, REG_BUS_TIMING_0, 0x14);
        write32(&mut t, REG_BUS_TIMING_1, 0x2C);
        assert_eq!(read32(&t, REG_BUS_TIMING_0) & 0xFF, 0x14);
        assert_eq!(read32(&t, REG_BUS_TIMING_1) & 0xFF, 0x2C);
        // Leave reset mode, then attempt to reprogram: ignored.
        write32(&mut t, REG_MODE, 0x00);
        write32(&mut t, REG_BUS_TIMING_0, 0x55);
        assert_eq!(read32(&t, REG_BUS_TIMING_0) & 0xFF, 0x14);
    }

    #[test]
    fn tx_request_completes_and_latches_tx_interrupt() {
        let mut t = new();
        write32(&mut t, REG_MODE, 0x00); // operating mode
        write32(&mut t, REG_CMD, CMD_TX_REQ);
        let status = read32(&t, REG_STATUS);
        assert_eq!(status & STATUS_TX_BUF, STATUS_TX_BUF);
        assert_eq!(status & STATUS_TX_COMPLETE, STATUS_TX_COMPLETE);
        // Interrupt latched, and read-and-clear empties it.
        assert_eq!(t.take_interrupts() & INT_TX, INT_TX);
        assert_eq!(t.take_interrupts(), 0);
    }

    #[test]
    fn self_reception_sets_rx_available() {
        let mut t = new();
        write32(&mut t, REG_MODE, 0x00);
        write32(&mut t, REG_CMD, CMD_SELF_RX);
        let status = read32(&t, REG_STATUS);
        assert_eq!(status & STATUS_RX_BUF, STATUS_RX_BUF);
        assert_eq!(t.take_interrupts() & (INT_TX | INT_RX), INT_TX | INT_RX);
    }

    #[test]
    fn rx_interrupt_stays_asserted_until_the_last_frame_is_released() {
        let mut t = new();
        write32(&mut t, REG_MODE, 0);
        write32(&mut t, REG_INT_ENA, INT_RX);
        for _ in 0..2 {
            write32(&mut t, REG_CMD, CMD_SELF_RX);
        }
        assert_eq!(t.take_interrupts(), INT_TX | INT_RX);
        assert_eq!(read32(&t, 0x0C), INT_RX);
        assert_eq!(t.take_interrupts(), INT_RX);
        write32(&mut t, REG_CMD, CMD_RELEASE_RX_BUF);
        assert_eq!(read32(&t, 0x0C), INT_RX);
        assert_eq!(t.tick().explicit_irqs, Some(vec![ETS_CAN_INTR_SOURCE]));
        write32(&mut t, REG_CMD, CMD_RELEASE_RX_BUF);
        assert!(t.tick().explicit_irqs.is_none());
        assert_eq!(read32(&t, 0x0C), 0);
        assert_eq!(t.take_interrupts(), 0);
    }

    #[test]
    fn cmd_register_reads_zero() {
        let mut t = new();
        write32(&mut t, REG_CMD, 0xFF);
        assert_eq!(read32(&t, REG_CMD), 0);
    }

    #[test]
    fn acceptance_filter_bytes_round_trip_in_reset_mode() {
        let mut t = new();
        // In reset mode 0x40..0x5C are ACR0..3 / AMR0..3: 8-bit registers
        // whose upper 24 bits read 0.
        write32(&mut t, 0x40, 0xDEAD_BEEF);
        write32(&mut t, 0x44, 0x0011_2233);
        assert_eq!(read32(&t, 0x40), 0xEF);
        assert_eq!(read32(&t, 0x44), 0x33);
    }

    #[test]
    fn bitrate_uses_the_six_bit_prescaler_and_brp_div() {
        let mut t = new();
        // TWAI_TIMING_CONFIG_500KBITS(): brp 8, tseg1 15, tseg2 4.
        write32(&mut t, REG_BUS_TIMING_0, 0x03);
        write32(&mut t, REG_BUS_TIMING_1, (3 << 4) | 14);
        assert_eq!(t.bitrate(), 500_000);
        // SJW bits[7:6] are not part of the prescaler.
        write32(&mut t, REG_BUS_TIMING_0, 0xC3);
        assert_eq!(t.bitrate(), 500_000);
        // BRP_DIV (INT_ENA bit 4) doubles it: TWAI_TIMING_CONFIG_250KBITS
        // has brp 16 = 2 × (3 + 1) × 2 on the classic ESP32.
        write32(&mut t, REG_INT_ENA, 1 << 4);
        assert_eq!(read32(&t, REG_INT_ENA), 1 << 4);
        assert_eq!(t.bitrate(), 250_000);
        // BRP_DIV is not an interrupt enable.
        write32(&mut t, REG_CMD, CMD_TX_REQ);
        assert!(t.tick().explicit_irqs.is_none());
    }

    #[test]
    fn tx_interrupt_drives_ets_can_intr_source() {
        let mut t = new();
        write32(&mut t, REG_INT_ENA, INT_TX);
        write32(&mut t, REG_MODE, 0x00);
        write32(&mut t, REG_CMD, CMD_TX_REQ);
        assert_eq!(t.tick().explicit_irqs, Some(vec![ETS_CAN_INTR_SOURCE]));
        // The INTERRUPT register read clears the latch, and the line drops.
        assert_eq!(read32(&t, 0x0C), INT_TX);
        assert!(t.tick().explicit_irqs.is_none());
    }

    #[test]
    fn runtime_snapshot_round_trips() {
        let mut t = new();
        // Program bus timing and ACR0 while in reset mode, then enter
        // operating mode.
        write32(&mut t, REG_BUS_TIMING_0, 0x14);
        write32(&mut t, 0x40, 0xCAFE_F00D);
        write32(&mut t, REG_MODE, 0x00);
        let blob = t.runtime_snapshot();
        let mut t2 = new();
        t2.restore_runtime_snapshot(&blob).unwrap();
        assert_eq!(read32(&t2, REG_MODE) & MODE_RESET, 0);
        assert_eq!(read32(&t2, REG_BUS_TIMING_0) & 0xFF, 0x14);
        write32(&mut t2, REG_MODE, MODE_RESET);
        assert_eq!(read32(&t2, 0x40), 0x0D);
    }

    #[test]
    fn dport_routes_twai_via_pro_can_int_map_not_ledc() {
        use crate::peripherals::esp32::dport::Dport;

        // SVD / ESP-IDF dport_reg.h: PRO_LEDC_INT_MAP = 0x1B0 (source 43),
        // PRO_CAN_INT_MAP = 0x1B8 (source 45).
        const PRO_LEDC_INT_MAP: u64 = 0x1B0;
        const PRO_CAN_INT_MAP: u64 = 0x1B8;

        let mut t = new();
        write32(&mut t, REG_INT_ENA, INT_TX);
        write32(&mut t, REG_MODE, 0x00);
        write32(&mut t, REG_CMD, CMD_TX_REQ);
        let irqs = t.tick().explicit_irqs.expect("twai asserts its source");
        assert_eq!(irqs, vec![45]);

        // Negative control: routing only PRO_LEDC_INT_MAP (source 43) must not
        // deliver TWAI interrupts.
        let mut dport = Dport::new();
        dport.write_u32(PRO_LEDC_INT_MAP, 9).unwrap();
        assert_eq!(dport.route_sources(&irqs)[0] & (1 << 9), 0);

        // Positive: routing PRO_CAN_INT_MAP (0x1B8, source 45) delivers slot 9.
        dport.write_u32(PRO_CAN_INT_MAP, 9).unwrap();
        assert_ne!(dport.route_sources(&irqs)[0] & (1 << 9), 0);
    }
}
