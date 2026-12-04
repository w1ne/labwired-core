// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! GPIO peripheral for ESP32-S3.
//!
//! Base address `DR_REG_GPIO_BASE = 0x6000_4000`, architected span
//! 0x000..0x700 (last register `GPIO_DATE` @ 0x6FC). Per ESP32-S3 TRM §5.5.
//!
//! ## Behavioral model (Plan 3 — unchanged by the register-file slice)
//!
//! - Output direction (ENABLE/ENABLE_W1TS/ENABLE_W1TC @ 0x20/0x24/0x28)
//! - Output value (OUT/OUT_W1TS/OUT_W1TC @ 0x04/0x08/0x0C) with synchronous
//!   [`GpioObserver`] notification on every pin transition
//! - Input value (IN @ 0x3C / IN1 @ 0x40). A pad reads its external drive
//!   (`set_pin_input` / board stimulus) when one is asserted, otherwise the
//!   IO_MUX pad's weak pull-up (`FUN_WPU`) — this is what makes Arduino
//!   `pinMode(pin, INPUT_PULLUP)` read 1 on a released pin. The IO_MUX bank is
//!   shared in by `SystemBus::wire_esp32s3_pad_controls`; with no IO_MUX on the
//!   bus every released pad reads 0, exactly as before.
//! - Boot straps (STRAP @ 0x38, read-only): 0x8 = SPI_FAST_FLASH_BOOT
//!   (GPIO0 high), captured from silicon over JTAG — the SVD reset value (0)
//!   would send the boot ROM into download mode
//! - PIN0..31 int_type/int_ena fields (bits [9:7] / bit 13) kept in sync with
//!   the stored register word, and the GPIO interrupt for GPIO0..48:
//!   `GPIO_STATUS` / `GPIO_STATUS1` latched per INT_TYPE from changes of
//!   `GPIO_IN` / `GPIO_IN1`, `GPIO_PCPU_INT` / `GPIO_PCPU_INT1`, and
//!   interrupt-matrix source 16 while either is non-zero
//! - `gpio_net` membership for GPIO0..48 (see `crate::peripherals::esp_gpio_net`)
//!
//! ## Register file
//!
//! All 397 architected registers of the ESP32-S3 SVD `GPIO` block are
//! modeled: each register is seeded with its SVD reset value and a write
//! applies the register's writable-bit mask
//! (`stored = (stored & !wmask) | (value & wmask)`) — read-only registers
//! (PCPU_INT, PCPU_NMI_INT, CPUSDIO_INT and their `1` twins, STATUS_NEXT,
//! STATUS_NEXT1, STRAP) ignore writes. The PIN0..53 array (0x74, stride 4),
//! FUNC0..255_IN_SEL_CFG (0x154) and FUNC0..53_OUT_SEL_CFG (0x554) arrays are
//! handled as offset ranges sharing one `(reset, wmask)` spec each. The
//! second-bank registers (OUT1/ENABLE1/STATUS/STATUS1 with their W1TS/W1TC
//! views, IN1, pins 32..53) are masked storage with architected
//! write-1-to-set / write-1-to-clear arithmetic — no interrupt semantics or
//! GPIO-matrix routing is invented on top.
//!
//! Offsets outside the architected map (the 0x630..0x6F8 hole and everything
//! at/above 0x700) read as zero and ignore writes, NOT round-trip, so the SVD
//! behavioral coverage probe cannot mistake this model for generic storage.
//!
//! Reset values and write masks are sourced from the ESP32-S3 SVD; they are
//! NOT validated against silicon dumps (except STRAP, see above). The SVD
//! marks IN/IN1's `DATA_NEXT` field read-write — the TRM documents the
//! registers as read-only on silicon — so a write to IN/IN1 stores into the
//! same cell `set_pin_input` drives, keeping read-back coherent.
//!
//! ## GpioObserver
//!
//! The peripheral notifies registered observers synchronously on every
//! pin transition. Observers receive `(pin, from, to, sim_cycle)` and
//! must not panic.
//!
//! Both the firmware OUT-register write path (`apply_out` for bank-0 GPIO0..31,
//! `apply_out1` for bank-1 GPIO32..53) and the peripheral-driven
//! `drive_pad_output` seam (RMT Stage 1 — what a timed WS2812/RMT playback
//! engine will call) funnel through those SAME chokepoints, so an observer
//! captures pad-level edges identically no matter which source or bank flips the
//! pad. Bank 1 matters because the onboard NeoPixel on most S3 boards is GPIO48.

use crate::pins::{External, InputChange, PinPort};
use crate::{CycleClock, Peripheral, PeripheralTickResult, SimResult};
use std::sync::Arc;

const BT_SELECT: u64 = 0x00;
const OUT: u64 = 0x04;
const OUT_W1TS: u64 = 0x08;
const OUT_W1TC: u64 = 0x0C;
const OUT1: u64 = 0x10;
const OUT1_W1TS: u64 = 0x14;
const OUT1_W1TC: u64 = 0x18;
const SDIO_SELECT: u64 = 0x1C;
const ENABLE: u64 = 0x20;
const ENABLE_W1TS: u64 = 0x24;
const ENABLE_W1TC: u64 = 0x28;
const ENABLE1: u64 = 0x2C;
const ENABLE1_W1TS: u64 = 0x30;
const ENABLE1_W1TC: u64 = 0x34;
/// GPIO_STRAP_REG: latched boot-mode straps. The real boot ROM reads this to
/// choose flash-boot vs download. Reset seeded to 0x8 = SPI_FAST_FLASH_BOOT
/// (GPIO0 high), captured from silicon over JTAG.
const STRAP: u64 = 0x38;
const IN: u64 = 0x3C;
const IN1: u64 = 0x40;
const STATUS: u64 = 0x44;
const STATUS_W1TS: u64 = 0x48;
const STATUS_W1TC: u64 = 0x4C;
const STATUS1: u64 = 0x50;
const STATUS1_W1TS: u64 = 0x54;
const STATUS1_W1TC: u64 = 0x58;
/// PCPU_INT (0x5C), PCPU_NMI_INT (0x60), CPUSDIO_INT (0x64) — RO.
const PCPU_INT: u64 = 0x5C;
const PCPU_NMI_INT: u64 = 0x60;
/// PCPU_INT1 (0x68), PCPU_NMI_INT1 (0x6C), CPUSDIO_INT1 (0x70) — RO.
const PCPU_INT1: u64 = 0x68;
const PCPU_NMI_INT1: u64 = 0x6C;
const CPUSDIO_INT1: u64 = 0x70;
/// PIN0..PIN53 @ 0x74 + n*4 (SVD dim=54, stride 4).
const PIN0: u64 = 0x74;
const PIN31: u64 = PIN0 + 31 * 4;
const PIN53: u64 = PIN0 + 53 * 4;
const STATUS_NEXT: u64 = 0x14C;
const STATUS_NEXT1: u64 = 0x150;
/// FUNC0..255_IN_SEL_CFG @ 0x154 + n*4 (SVD dim=256, stride 4).
const FUNC0_IN_SEL_CFG: u64 = 0x154;
const FUNC255_IN_SEL_CFG: u64 = FUNC0_IN_SEL_CFG + 255 * 4;
/// FUNC0..53_OUT_SEL_CFG @ 0x554 + n*4 (SVD dim=54, stride 4).
const FUNC0_OUT_SEL_CFG: u64 = 0x554;
const FUNC53_OUT_SEL_CFG: u64 = FUNC0_OUT_SEL_CFG + 53 * 4;
const CLOCK_GATE: u64 = 0x62C;
/// `ETS_GPIO_INTR_SOURCE` on the ESP32-S3 interrupt matrix (esp-idf
/// `soc/esp32s3/include/soc/interrupts.h`).
const GPIO_INTR_SOURCE: u32 = 16;
/// GPIO_DATE (0x6FC) — version stamp, last architected register.
const REG_DATE: u64 = 0x6FC;

/// Second-bank registers carry GPIO32..53 → 22 valid bits.
const BANK1_MASK: u32 = 0x003F_FFFF;
/// PINn writable bits per SVD: sync stages [4:0] (bits 5/6 reserved),
/// pad_driver bit 7 + INT_TYPE [9:7] region, WAKEUP_ENABLE bit 10,
/// CONFIG [12:11], INT_ENA [17:13].
const PIN_WMASK: u32 = 0x0003_FF9F;

/// One word past the last architected register (`REG_DATE` @ 0x6FC).
const NWORDS: usize = 0x700 / 4;

/// Number of GPIO pads with a `FUNCn_OUT_SEL_CFG` entry (GPIO0..53).
const PAD_COUNT: u8 = 54;
/// Pads the package has (`SOC_GPIO_PIN_COUNT = 49`, esp-idf
/// `soc/esp32s3/include/soc/soc_caps.h`): GPIO0..48. The register file
/// carries 54 (PIN0..53, FUNC0..53_OUT_SEL_CFG); GPIO49..53 have no pad and
/// no `IO_MUX_GPIOn_REG`, so the pin interface stops at 48.
const PIN_COUNT: u8 = 49;
/// `GPIO_FUNCn_OUT_SEL_CFG.out_sel` field width: bits [8:0] pick which internal
/// peripheral output signal drives pad `n` (ESP32-S3 TRM §5.4 GPIO matrix).
const OUT_SEL_MASK: u32 = 0x1FF;
/// `out_sel` sentinel meaning "pad driven directly by the `GPIO_OUT` latch"
/// (plain GPIO output, matrix bypassed). esp-idf `SIG_GPIO_OUT_IDX`; note this
/// is 256 on the S3, not 128 as on the C3. It is also the reset value of every
/// `FUNCn_OUT_SEL_CFG` register (see `spec()` → 0x100).
const SIG_GPIO_OUT: u32 = 256;

/// GPIO-matrix OUTPUT signal indices of the RMT TX channels (esp-idf
/// `soc/esp32s3/include/soc/gpio_sig_map.h` — `RMT_SIG_OUT0..3_IDX`; on the S3
/// the RMT in/out share one matrix index per channel). A timed RMT channel
/// finds the pad it drives by calling
/// [`Esp32s3Gpio::pads_for_output_signal`] with its channel's index.
/// GPIO-matrix OUTPUT signal indices of the I²C0 controller, from esp-idf
/// `soc/esp32s3/include/soc/gpio_sig_map.h` (`I2CEXT0_SCL_OUT_IDX` /
/// `I2CEXT0_SDA_OUT_IDX`). These are S3 numbers and differ from the C3's
/// 53/54 — the matrix index space is per-chip, so a pad routed by index alone
/// must never be assumed portable between ESP families.
const SIG_I2CEXT0_SCL: u32 = 89;
const SIG_I2CEXT0_SDA: u32 = 90;
/// The I²C1 controller's (`I2CEXT1_SCL` / `I2CEXT1_SDA`, same header; the
/// input indices are the same numbers). Classic ESP32 spells them 95/96.
const SIG_I2CEXT1_SCL: u32 = 91;
const SIG_I2CEXT1_SDA: u32 = 92;

/// One I²C controller's matrix signals `(SCL, SDA)` and the names its pads
/// report.
#[derive(Debug, Clone, Copy)]
pub(crate) struct I2cSignals {
    scl: u32,
    sda: u32,
    names: [&'static str; 2],
}

/// I2C_EXT0 (`i2c0`).
pub(crate) const I2C0_SIGNALS: I2cSignals = I2cSignals {
    scl: SIG_I2CEXT0_SCL,
    sda: SIG_I2CEXT0_SDA,
    names: ["I2CEXT0_SCL", "I2CEXT0_SDA"],
};

/// I2C_EXT1 (`i2c1`, 0x6002_7000).
pub(crate) const I2C1_SIGNALS: I2cSignals = I2cSignals {
    scl: SIG_I2CEXT1_SCL,
    sda: SIG_I2CEXT1_SDA,
    names: ["I2CEXT1_SCL", "I2CEXT1_SDA"],
};

/// GPIO-matrix OUTPUT signal indices of GP-SPI2 (FSPI) — the controller
/// arduino-esp32's `SPIClass SPI(FSPI)` drives. esp-idf
/// `soc/esp32s3/include/soc/gpio_sig_map.h`: `FSPICLK_OUT_IDX` :194,
/// `FSPID_OUT_IDX` :198, `FSPICS0_OUT_IDX` :212.
///
/// ⚠️ S3 numbers. The C3 spells the same three signals 63/65/68 and the classic
/// ESP32's VSPI is 63/65/68 as well — identical VALUES with a different
/// meaning, which is precisely why a sibling's constant must never be borrowed:
/// on the S3, 63 is not a SPI signal at all.
const SIG_FSPICLK: u32 = 101;
const SIG_FSPID: u32 = 103;
const SIG_FSPICS0: u32 = 110;
/// `FSPIQ_IN_IDX` / `FSPIQ_OUT_IDX` (`gpio_sig_map.h` :196): GP-SPI2's MISO,
/// an input of a master and an output of a slave. Bound only for a controller
/// that can take part in a world `gpio_net` (its cell has a MISO line).
const SIG_FSPIQ: u32 = 102;

/// GPIO-matrix signal indices of GP-SPI3, the S3's second general-purpose SPI
/// (`spi3`, 0x6002_5000): `SPI3_CLK` 66, `SPI3_Q` 67, `SPI3_D` 68, `SPI3_CS0`
/// 71, in and out alike (esp-idf `soc/esp32s3/include/soc/gpio_sig_map.h`;
/// esp-metadata-generated `_generated_esp32s3.rs` `InputSignal` /
/// `OutputSignal`). Not the classic part's VSPI 63..68 and not the C3's FSPI.
const SIG_SPI3_CLK: u32 = 66;
const SIG_SPI3_Q: u32 = 67;
const SIG_SPI3_D: u32 = 68;
const SIG_SPI3_CS0: u32 = 71;

/// One GP-SPI's matrix signals: `[CLK, D (MOSI), CS0, Q (MISO)]`, with the
/// names the pads report.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SpiSignals {
    sigs: [u32; 4],
    names: [&'static str; 4],
}

/// GP-SPI2 (FSPI, `spi2`), the controller Arduino's `SPI` drives.
pub(crate) const SPI2_SIGNALS: SpiSignals = SpiSignals {
    sigs: [SIG_FSPICLK, SIG_FSPID, SIG_FSPICS0, SIG_FSPIQ],
    names: ["SPI2_SCK", "SPI2_MOSI", "SPI2_CS", "SPI2_MISO"],
};

/// GP-SPI3 (`spi3`).
pub(crate) const SPI3_SIGNALS: SpiSignals = SpiSignals {
    sigs: [SIG_SPI3_CLK, SIG_SPI3_D, SIG_SPI3_CS0, SIG_SPI3_Q],
    names: ["SPI3_SCK", "SPI3_MOSI", "SPI3_CS", "SPI3_MISO"],
};
/// `GPIO_FUNCn_IN_SEL_CFG_REG` on the S3: the pad in [5:0], `SEL` (route the
/// signal through the matrix) at bit 7 (esp32s3 PAC `gpio::func_in_sel_cfg`,
/// TRM §6.14). The S3 input signal numbers of SPI2 and I2C0 equal their
/// output numbers above (`FSPICLK_IN_IDX` 101, `I2CEXT0_SCL_IN_IDX` 89, ...).
const IN_SEL_LAYOUT: crate::peripherals::esp_gpio_net::InSelLayout =
    crate::peripherals::esp_gpio_net::InSelLayout {
        pad_mask: 0x3F,
        sel_bit: 1 << 7,
    };
/// GPIO-matrix OUTPUT signal indices of the UART transmitters (esp-idf
/// `gpio_sig_map.h` :39 `U0TXD_OUT_IDX`, :45 `U1TXD_OUT_IDX`,
/// :51 `U2TXD_OUT_IDX`).
///
/// ⚠️ The DEFAULT `U0TXD` pad (GPIO43) reaches the pin through IO_MUX
/// function 0 (`io_mux_reg.h` :407), NOT through this matrix, so a stock
/// `Serial.begin()` leaves that route dark and the pad rightly keeps reading the
/// GPIO latch. The route lights up when firmware remaps TX — and UART2 has no
/// IO_MUX route on the S3 at all, so it is matrix-only.
const SIG_U0TXD: u32 = 12;
const SIG_U1TXD: u32 = 15;
const SIG_U2TXD: u32 = 18;

/// Line indices within the I²C controller's published pad lines.
const I2C_LINE_SCL: usize = super::i2c::LINE_SCL;
const I2C_LINE_SDA: usize = super::i2c::LINE_SDA;

/// GPIO-matrix OUTPUT index of LEDC channel 0 — esp-idf
/// `soc/esp32s3/include/soc/gpio_sig_map.h` `LEDC_LS_SIG_OUT0_IDX`; the eight
/// channel outputs are contiguous (73..80).
const SIG_LEDC_LS_OUT0: u32 = 73;

pub const RMT_SIG_OUT0: u32 = 81;
pub const RMT_SIG_OUT1: u32 = 82;
pub const RMT_SIG_OUT2: u32 = 83;
pub const RMT_SIG_OUT3: u32 = 84;

/// GPIO-matrix OUTPUT signal index → name, for the signals the S3 model cares
/// about (currently the RMT TX channels). Unmapped indices → `None` (never a
/// guess), matching the C3 `c3_out_signal_name` convention.
fn s3_out_signal_name(idx: u32) -> Option<&'static str> {
    Some(match idx {
        SIG_I2CEXT0_SCL => "I2CEXT0_SCL",
        SIG_I2CEXT0_SDA => "I2CEXT0_SDA",
        SIG_I2CEXT1_SCL => "I2CEXT1_SCL",
        SIG_I2CEXT1_SDA => "I2CEXT1_SDA",
        SIG_SPI3_CLK => "SPI3_CLK",
        SIG_SPI3_Q => "SPI3_Q",
        SIG_SPI3_D => "SPI3_D",
        SIG_SPI3_CS0 => "SPI3_CS0",
        SIG_LEDC_LS_OUT0..=80 => {
            crate::peripherals::esp32s3::ledc::LEDC_LINES[(idx - SIG_LEDC_LS_OUT0) as usize]
        }
        RMT_SIG_OUT0 => "RMT_SIG_OUT0",
        RMT_SIG_OUT1 => "RMT_SIG_OUT1",
        RMT_SIG_OUT2 => "RMT_SIG_OUT2",
        RMT_SIG_OUT3 => "RMT_SIG_OUT3",
        _ => return None,
    })
}

/// `(reset value, writable-bit mask)` for the architected register at word
/// index `word` (offset `word * 4`), exactly per the ESP32-S3 SVD `GPIO`
/// block; `None` = hole in the register map (reads 0, ignores writes).
/// `wmask == 0` = read-only register (writes ignored, reset value sticks).
const fn spec(word: usize) -> Option<(u32, u32)> {
    match (word as u64) * 4 {
        BT_SELECT => Some((0x0000_0000, 0xFFFF_FFFF)),
        // OUT group: behavioral overlay (apply_out + observers).
        OUT..=OUT_W1TC => Some((0x0000_0000, 0xFFFF_FFFF)),
        OUT1..=OUT1_W1TC => Some((0x0000_0000, BANK1_MASK)),
        SDIO_SELECT => Some((0x0000_0000, 0x0000_00FF)),
        // ENABLE group: behavioral overlay.
        ENABLE..=ENABLE_W1TC => Some((0x0000_0000, 0xFFFF_FFFF)),
        ENABLE1..=ENABLE1_W1TC => Some((0x0000_0000, BANK1_MASK)),
        STRAP => Some((0x0000_0008, 0x0000_0000)), // RO, silicon-captured
        IN => Some((0x0000_0000, 0xFFFF_FFFF)),    // behavioral (effective_input)
        IN1 => Some((0x0000_0000, BANK1_MASK)),
        STATUS..=STATUS_W1TC => Some((0x0000_0000, 0xFFFF_FFFF)),
        STATUS1..=STATUS1_W1TC => Some((0x0000_0000, BANK1_MASK)),
        PCPU_INT..=CPUSDIO_INT1 => Some((0x0000_0000, 0x0000_0000)), // RO
        PIN0..=PIN53 => Some((0x0000_0000, PIN_WMASK)),
        STATUS_NEXT => Some((0x0000_0000, 0x0000_0000)), // RO
        STATUS_NEXT1 => Some((0x0000_0000, 0x0000_0000)), // RO
        FUNC0_IN_SEL_CFG..=FUNC255_IN_SEL_CFG => Some((0x0000_0000, 0x0000_00FF)),
        FUNC0_OUT_SEL_CFG..=FUNC53_OUT_SEL_CFG => Some((0x0000_0100, 0x0000_0FFF)),
        CLOCK_GATE => Some((0x0000_0001, 0x0000_0001)),
        REG_DATE => Some((0x0190_7040, 0x0FFF_FFFF)),
        _ => None,
    }
}

/// Edge-observation contract for anything watching this port's pads.
/// Declared in [`peripherals::device`](crate::peripherals::device) — ONE
/// declaration shared by every GPIO family — and re-exported here so every
/// existing `impl`, bound and intra-doc link at this path keeps resolving.
///
/// It used to be declared separately, byte for byte, in the classic-ESP32
/// and S3 GPIO models. Two identical traits are two types: a component that
/// wanted edges on both families wrote the same `impl` twice, and every
/// call site accepting an observer carried a two-trait bound that no third
/// family could satisfy without a third copy of all of it.
pub use crate::peripherals::device::GpioObserver;

/// ESP32-S3 GPIO peripheral. Mapped at 0x6000_4000.
pub struct Esp32s3Gpio {
    /// Register file for the architected map (word-indexed; holes stay 0 and
    /// are never read back — `spec()` gates both directions). OUT, ENABLE and
    /// IN live in the dedicated behavioral fields below instead.
    regs: [u32; NWORDS],
    enable: u32,
    out: u32,
    /// Bank-1 output latch for GPIO32..53 (bits 0..21 = pins 32..53), masked to
    /// [`BANK1_MASK`]. Served in place of `regs[OUT1/4]` so `apply_out1` can fire
    /// observers on bank-1 pad transitions (e.g. the onboard NeoPixel on GPIO48).
    out1: u32,
    /// Host/board-driven pad levels, `[bank0 = GPIO0..31, bank1 = GPIO32..53]`.
    /// A bit only has electrical authority when the matching
    /// [`Self::external_drive_mask`] bit is set; otherwise the IO_MUX pull-up
    /// (if any) supplies the released level.
    external_levels: [u32; 2],
    external_drive_mask: [u32; 2],
    /// Shared IO_MUX per-pad register words (`IO_MUX_GPIOn_REG`). Installed by
    /// `SystemBus::wire_esp32s3_pad_controls`. The pad's weak pull-up is an
    /// electrical input condition, so it is kept separate from the output
    /// matrix in `pad_routes`.
    pad_controls: Option<super::io_mux::PadControls>,
    /// Live I²C0 wire levels shared with the I²C controller, installed at bus
    /// wiring time (`SystemBus::wire_esp32s3_i2c_pads`). Pads whose output
    /// matrix routes `I2CEXT0_SCL`/`SDA` read the wire here instead of the
    /// GPIO_OUT latch.
    /// Pads bound to peripheral wires, resolved against this port's live
    /// output matrix. Empty until `SystemBus::wire_esp32s3_i2c_pads` binds them.
    pad_routes: crate::peripherals::pad_routing::PadRoutes,
    /// `Some` while the logic analyzer watches pads on this port in push mode
    /// ([`PinPort::install_watch`]). Every register write and external input
    /// is bracketed for it, and matrix-routed pads are registered with the
    /// I²C wire so IT reports their transitions at the cycles they occurred.
    /// Not snapshot state — the watch is re-armed by the frontend after a
    /// resume.
    watch: Option<crate::pins::PadWatch>,
    int_enable: u32,
    int_type: [u8; 32],
    /// Matrix-line change detector for the scheduler chain.
    irq_watch: crate::peripherals::esp_gpio_net::IrqLevelWatch,
    /// Peripheral input signals bound to wire lines (`FUNCn_IN_SEL_CFG`).
    in_routes: crate::peripherals::esp_gpio_net::MatrixInputs,
    /// GPIO0..48 on a world `gpio_net` ([`PinPort::join_wire`]), bit = pad.
    net_pads: u64,
    /// Outside levels that reached a pad an input signal reads, for the bus
    /// to hand to the line's peripheral (`Peripheral::take_wire_input_edges`).
    wire_edges: Vec<crate::peripherals::pad_lines::WireInputEdge>,
    cycle: u64,
    /// Bus cycle clock — stamps pin edges when the walk is deleted.
    clock: Option<CycleClock>,
    observers: Vec<Arc<dyn GpioObserver>>,
    /// Lock-free mirror of every pad's `FUNCn_OUT_SEL_CFG.out_sel`, shared with
    /// the I²C controllers so a slave can be reached through whichever one the
    /// firmware routes to its pads (see `peripherals::i2c_matrix`). Kept in
    /// step by [`Self::set_reg_masked`], the one writer of those registers.
    out_sel_view: Arc<OutSelView>,
    /// The RTC IO MUX this port shares GPIO0..21 (RTC_GPIO0..21) with, handed
    /// over by the bus at attach ([`Peripheral::attach_rtc_io_pads`]). A pad
    /// whose `MUX_SEL` is set is driven by the RTC GPIO, not by `GPIO_OUT` /
    /// `GPIO_ENABLE` or the matrix, with the RTC_IO `RUE` / `RDE` pulls and
    /// `FUN_IE`. In the digital domain the IO_MUX pulls stay in charge
    /// (`SOC_GPIO_SUPPORT_RTC_INDEPENDENT`). See
    /// [`crate::peripherals::esp_rtc_io`]. `None`: no RTC_IO on the bus.
    rtc: Option<Arc<crate::peripherals::esp_rtc_io::RtcIoPads>>,
}

/// The S3 output matrix as [`crate::peripherals::i2c_matrix::PadOutMatrix`]:
/// one `out_sel` per pad, readable without the GPIO model.
#[derive(Debug)]
pub struct OutSelView {
    sel: Vec<std::sync::atomic::AtomicU32>,
}

impl OutSelView {
    fn new() -> Self {
        Self {
            sel: (0..PAD_COUNT)
                .map(|_| std::sync::atomic::AtomicU32::new(SIG_GPIO_OUT))
                .collect(),
        }
    }

    fn set(&self, pad: u8, signal: u32) {
        if let Some(cell) = self.sel.get(pad as usize) {
            cell.store(signal, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl crate::peripherals::i2c_matrix::PadOutMatrix for OutSelView {
    fn out_signal(&self, pad: u8) -> Option<u32> {
        self.sel
            .get(pad as usize)
            .map(|cell| cell.load(std::sync::atomic::Ordering::Relaxed))
    }
}

impl Esp32s3Gpio {
    fn stamp_cycle(&self) -> u64 {
        self.clock.as_ref().map(|c| c.now()).unwrap_or(self.cycle)
    }

    pub fn new() -> Self {
        let mut regs = [0u32; NWORDS];
        let mut w = 0;
        while w < NWORDS {
            if let Some((reset, _)) = spec(w) {
                regs[w] = reset;
            }
            w += 1;
        }
        Self {
            regs,
            enable: 0,
            out: 0,
            out1: 0,
            external_levels: [0; 2],
            external_drive_mask: [0; 2],
            pad_controls: None,
            pad_routes: crate::peripherals::pad_routing::PadRoutes::new(),
            watch: None,
            int_enable: 0,
            int_type: [0; 32],
            irq_watch: Default::default(),
            in_routes: Default::default(),
            net_pads: 0,
            wire_edges: Vec::new(),
            cycle: 0,
            clock: None,
            observers: Vec::new(),
            out_sel_view: Arc::new(OutSelView::new()),
            rtc: None,
        }
    }

    /// `true` when the RTC IO MUX owns `pin` (`MUX_SEL` = 1).
    #[inline]
    fn in_rtc(&self, pin: u8) -> bool {
        self.rtc
            .as_ref()
            .is_some_and(|r| pin < 64 && r.rtc_mask() & (1u64 << pin) != 0)
    }

    /// The output-matrix selector the routing seam resolves pads against:
    /// [`Self::out_sel`], except a pad the RTC IO MUX owns carries no matrix
    /// signal (its output comes from the RTC GPIO; the route stays
    /// programmed but dark until `MUX_SEL` clears).
    #[inline]
    fn route_sel(&self, pin: u8) -> Option<u32> {
        if self.in_rtc(pin) {
            return None;
        }
        self.out_sel(pin)
    }

    /// Tell the RTC IO MUX what the pads see from here (the outside's levels,
    /// `GPIO_IN`), for `RTC_GPIO_IN` and its interrupts. After every pad
    /// mutation on this side.
    fn sync_rtc_inputs(&self) {
        let Some(rtc) = &self.rtc else {
            return;
        };
        let wide = |w: [u32; 2]| u64::from(w[0]) | (u64::from(w[1]) << 32);
        rtc.set_inputs(crate::peripherals::esp_rtc_io::PadInputs {
            ext_mask: wide(self.external_drive_mask),
            stored: wide(self.external_levels),
            // RTC_GPIO0..21 are GPIO0..21: bank 0 is all the RTC side reads.
            digital: u64::from(self.effective_input(0)),
        });
    }

    pub fn add_observer(&mut self, obs: Arc<dyn GpioObserver>) {
        self.observers.push(obs);
    }

    /// Drive output pad `pin` (0..=48) to `level` from a *peripheral* source
    /// (e.g. the RMT / LED-strip output matrix bit-banging a WS2812 line),
    /// routing the transition through the SAME `apply_out` / `apply_out1`
    /// chokepoint — and therefore the same [`GpioObserver`] notification — a
    /// firmware OUT-register write takes. This is the RMT-Stage-1 output seam: a
    /// timed playback engine (Stage 2) calls this at each scheduled edge cycle
    /// and the observer sees `(pin, from, to, sim_cycle)` exactly as it would for
    /// a CPU-driven toggle.
    ///
    /// `pin < 32` drives bank-0 (`OUT`); `32..=48` drives bank-1 (`OUT1`, bit =
    /// `pin - 32`) — the onboard NeoPixel on most S3 boards is GPIO48. Costs
    /// nothing when `level` leaves the pad unchanged (both appliers early-out on
    /// `diff == 0`). Returns `false` for `pin > 48`.
    ///
    /// NOTE: this updates the OUT/OUT1 latch bit for `pin`, so a subsequent
    /// `read_gpio_output` (bank 0) or `OUT1` read (bank 1) reflects the
    /// peripheral-driven level. It does not touch ENABLE — Stage 1 assumes the
    /// pad is already configured as an output.
    pub fn drive_pad_output(&mut self, pin: u8, level: bool) -> bool {
        if pin > 48 {
            return false;
        }
        if pin < 32 {
            let mask = 1u32 << pin;
            let new_out = if level {
                self.out | mask
            } else {
                self.out & !mask
            };
            let states = self.state_snapshot();
            // The pad's own drive moving is an edge the GPIO interrupt sees
            // (TRM "GPIO Interrupt", input buffer on), same as a register write.
            let before = self.input_levels();
            self.apply_out(new_out);
            self.latch_input_edges(before);
            self.sync_rtc_inputs();
            self.state_report(states);
        } else {
            let mask = 1u32 << (pin - 32);
            let new_out1 = if level {
                self.out1 | mask
            } else {
                self.out1 & !mask
            };
            // Same as bank 0, but `GPIO_IN1` is only worth reading while a
            // bank-1 pin can latch (an RMT stream on GPIO48 edges often).
            let states = self.state_snapshot();
            let before = self.bank1_int_armed().then(|| self.input_levels());
            self.apply_out1(new_out1);
            if let Some(before) = before {
                self.latch_input_edges(before);
            }
            self.state_report(states);
        }
        true
    }

    /// The GPIO-matrix output selector for pad `pin` (`FUNCn_OUT_SEL_CFG.out_sel`,
    /// bits [8:0]) — which internal peripheral output signal drives the pad, or
    /// [`SIG_GPIO_OUT`] (256) for a plain GPIO output. `None` for `pin >= 54`.
    fn out_sel(&self, pin: u8) -> Option<u32> {
        if pin >= PAD_COUNT {
            return None;
        }
        Some(self.reg(FUNC0_OUT_SEL_CFG + (pin as u64) * 4) & OUT_SEL_MASK)
    }

    /// Pads (0..=53) whose GPIO-matrix output selector routes peripheral output
    /// `signal_idx` to the pad — the faithful S3 output-matrix lookup an RMT
    /// channel uses to discover which GPIO its waveform reaches (call with
    /// [`RMT_SIG_OUT0`]..[`RMT_SIG_OUT3`]). A signal may fan out to several pads,
    /// so every match is returned, in ascending pad order.
    ///
    /// Passing [`SIG_GPIO_OUT`] (256) would match every pad still at its reset
    /// selector — callers resolving a *peripheral* signal never do that.
    /// Run a pad mutation bracketed for push capture.
    #[inline]
    fn mutate_pads<R>(&mut self, mutate: impl FnOnce(&mut Self) -> R) -> R {
        crate::pins::watch_begin(self);
        let r = mutate(self);
        crate::pins::watch_end(self);
        r
    }

    /// `(bank, bank-relative bit mask)` of pad `pin`: GPIO0..31 are bank 0
    /// (`OUT` / `ENABLE` / `IN`), GPIO32..53 bank 1 at bit `pin - 32`
    /// (`OUT1` / `ENABLE1` / `IN1`). The PINn and FUNCn arrays are NOT banked:
    /// they take the pad number itself.
    fn bank_bit(pin: u8) -> (usize, u32) {
        ((pin / 32) as usize, 1u32 << (pin % 32))
    }

    /// The output latch and output enable of `bank`.
    fn out_enable(&self, bank: usize) -> (u32, u32) {
        if bank == 0 {
            (self.out, self.enable)
        } else {
            (self.out1, self.reg(ENABLE1))
        }
    }

    /// A pad in open drain (`PAD_DRIVER`) whose output latch holds a 1 and
    /// that the outside world holds ([`PinPort::set_external`]): its output
    /// stage is off and `GPIO_IN` / `GPIO_IN1` reads the wire. With nothing
    /// outside the model keeps its old reading (ENABLE alone decides).
    fn released_held_pad(&self, pin: u8) -> bool {
        if pin >= PIN_COUNT {
            return false;
        }
        let (bank, mask) = Self::bank_bit(pin);
        self.external_drive_mask[bank] & mask != 0
            && self.out_enable(bank).0 & mask != 0
            && self.reg(PIN0 + (pin as u64) * 4) & crate::peripherals::esp_gpio_net::PIN_PAD_DRIVER
                != 0
    }

    /// The pad's own output stage ([`PinPort::driver`]), either bank. A pad
    /// the matrix routes to a peripheral that publishes its wire is driven by
    /// it; one routed to a peripheral that publishes nothing has no known
    /// drive (`None`), so a world refuses it. Otherwise ENABLE / ENABLE1
    /// drives the latch and an open-drain (`PAD_DRIVER`) 1 is released. The
    /// pull is the IO_MUX `FUN_WPU` bit.
    ///
    /// A pad the RTC IO MUX owns is driven by the RTC GPIO alone, with the
    /// RTC_IO pulls.
    fn pad_driver(&self, pin: u8) -> Option<crate::pins::PadDriver> {
        use crate::pins::{PadDriver, Pull};
        if pin >= PIN_COUNT {
            return None;
        }
        if let Some(rtc) = self.rtc.as_ref().filter(|_| self.in_rtc(pin)) {
            return Some(rtc.view().driver(pin));
        }
        let (bank, mask) = Self::bank_bit(pin);
        let pull = if self.io_mux_pullup_mask()[bank] & mask != 0 {
            Pull::Up
        } else {
            Pull::None
        };
        // The peripheral says what its output stage does: a line it drives
        // drives the pad; a released or input line (an open-drain I²C line
        // at 1, an SPI slave's MISO while deselected) does not.
        if let Some((cell, line)) = self.pad_routes.active_line(pin, |p| self.route_sel(p)) {
            return Some(if cell.drives(line) {
                PadDriver::drive(cell.level(line)).with_pull(pull)
            } else {
                PadDriver::released(pull)
            });
        }
        let (out, enable) = self.out_enable(bank);
        if enable & mask == 0 {
            return Some(PadDriver::released(pull));
        }
        if self.out_sel(pin) != Some(SIG_GPIO_OUT) {
            // Routed to a peripheral signal that publishes no wire: nobody
            // can say what drives the pad.
            return None;
        }
        Some(
            PadDriver::output(
                out & mask != 0,
                self.reg(PIN0 + (pin as u64) * 4)
                    & crate::peripherals::esp_gpio_net::PIN_PAD_DRIVER
                    != 0,
            )
            .with_pull(pull),
        )
    }

    /// `GPIO_PCPU_INT_REG` (INT_ENA bit 0 = register bit 13) or
    /// `GPIO_PCPU_NMI_INT_REG` (bit 14) for `bank` 0 (`STATUS`), or their
    /// `..._INT1_REG` twins for bank 1 (`STATUS1`, bit `pad - 32`): the
    /// pending pins this CPU takes.
    fn cpu_int_bank(&self, bank: usize, ena_bit: u32) -> u32 {
        let mut out = 0;
        let mut pending = self.reg(if bank == 0 { STATUS } else { STATUS1 });
        while pending != 0 {
            let bit = u64::from(pending.trailing_zeros());
            pending &= pending - 1;
            if self.reg(PIN0 + (bank as u64 * 32 + bit) * 4) & (1 << ena_bit) != 0 {
                out |= 1 << bit;
            }
        }
        out
    }

    fn cpu_int(&self, ena_bit: u32) -> u32 {
        self.cpu_int_bank(0, ena_bit)
    }

    /// The `ETS_GPIO_INTR_SOURCE` matrix line: one source for every pad.
    fn irq_line(&self) -> bool {
        self.cpu_int(13) | self.cpu_int_bank(1, 13) != 0
    }

    /// `true` when some bank-1 pin has an `INT_TYPE`: only then does a write
    /// need `GPIO_IN1` before and after it.
    fn bank1_int_armed(&self) -> bool {
        use crate::peripherals::esp_gpio_net::int_type;
        (32..PIN_COUNT as u64).any(|pin| int_type(self.reg(PIN0 + pin * 4)) != 0)
    }

    /// The pad levels the GPIO interrupt compares, `[GPIO_IN, GPIO_IN1]`.
    /// `GPIO_IN1` is read only while a bank-1 pin can latch (see
    /// [`Self::bank1_int_armed`]); `None` otherwise, which a later latch
    /// reads as "no edge" (a pin armed by this very write sees no edge from
    /// before it was armed, only a level that holds).
    fn input_levels(&self) -> [Option<u32>; 2] {
        let in1 = self.bank1_int_armed().then(|| self.effective_input(1));
        [Some(self.effective_input(0)), in1]
    }

    /// Latch `GPIO_STATUS` / `GPIO_STATUS1` for every pin whose `GPIO_IN` /
    /// `GPIO_IN1` bit moved from `before` (an [`Self::input_levels`] pair;
    /// edge types) or whose level holds (level types). The interrupt reads
    /// the pad as `GPIO_IN` does.
    fn latch_input_edges(&mut self, before: [Option<u32>; 2]) {
        use crate::peripherals::esp_gpio_net::{edge_hits, int_type, level_hits};
        let banks = if self.bank1_int_armed() { 2 } else { 1 };
        for bank in 0..banks {
            let after = self.effective_input(bank);
            let before = before[bank].unwrap_or(after);
            let pads = if bank == 0 {
                32
            } else {
                u64::from(PIN_COUNT) - 32
            };
            let mut hit = 0u32;
            for bit in 0..pads {
                let kind = int_type(self.reg(PIN0 + (bank as u64 * 32 + bit) * 4));
                if kind == 0 {
                    continue;
                }
                let (b, a) = ((before >> bit) & 1 != 0, (after >> bit) & 1 != 0);
                if edge_hits(kind, b, a) || level_hits(kind, a) {
                    hit |= 1 << bit;
                }
            }
            if hit != 0 {
                let status = if bank == 0 { STATUS } else { STATUS1 };
                self.set_reg_masked(status, self.reg(status) | hit);
            }
        }
    }

    /// (level, four-state) of every pad, taken only while an observer is
    /// installed — the `--gpio-trace` path. Empty otherwise (no cost).
    fn state_snapshot(&self) -> Vec<(bool, crate::logic_capture::PadState)> {
        if self.observers.is_empty() {
            return Vec::new();
        }
        (0..PIN_COUNT).map(|pin| self.pad_state(pin)).collect()
    }

    fn pad_state(&self, pin: u8) -> (bool, crate::logic_capture::PadState) {
        use crate::logic_capture::{PadDrive, PadState};
        let level = <Self as Peripheral>::read_gpio_pad(self, pin).unwrap_or(false);
        let state = PadState::from_parts(
            Some(level),
            crate::pins::probe_drive(self, pin).unwrap_or(PadDrive::Driven),
        )
        .unwrap_or(PadState::Low);
        (level, state)
    }

    /// Fire `on_pin_state_change` for every pad whose four-state
    /// value moved since `before` (a [`Self::state_snapshot`]).
    fn state_report(&self, before: Vec<(bool, crate::logic_capture::PadState)>) {
        if before.is_empty() {
            return;
        }
        let cycle = self.stamp_cycle();
        for (pin, &(from, from_state)) in before.iter().enumerate() {
            let (to, to_state) = self.pad_state(pin as u8);
            if to_state != from_state {
                for obs in &self.observers {
                    obs.on_pin_state_change(pin as u8, from, to, from_state, to_state, cycle);
                }
            }
        }
    }

    /// Re-register watched pads with the wires that drive them, so a pad the
    /// matrix hands over (or takes back) follows its new source.
    fn sync_i2c_line_taps(&mut self) {
        if self.pad_routes.is_empty() {
            return;
        }
        let Some(watch) = self.watch.take() else {
            return;
        };
        let mut routes = std::mem::take(&mut self.pad_routes);
        routes.sync_taps(watch.tap(), watch.pairs(), |pin| self.route_sel(pin));
        self.pad_routes = routes;
        self.watch = Some(watch);
    }

    /// Bind an I²C controller's wire to the pads the output matrix can route it
    /// to. Called once at bus wiring time; which pad is live at any moment is
    /// then decided by `FUNCn_OUT_SEL`, through the shared routing seam.
    /// `signals` names the controller: [`I2C0_SIGNALS`] or [`I2C1_SIGNALS`].
    pub(crate) fn bind_i2c_lines(
        &mut self,
        lines: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
        signals: I2cSignals,
    ) {
        for pin in 0..PAD_COUNT {
            self.pad_routes.bind(
                lines,
                pin,
                Some(signals.scl),
                I2C_LINE_SCL,
                signals.names[0],
            );
            self.pad_routes.bind(
                lines,
                pin,
                Some(signals.sda),
                I2C_LINE_SDA,
                signals.names[1],
            );
        }
        // The controller reads both lines back through the input matrix
        // (open drain: it sees the wire it drives, and the other chips).
        self.in_routes.bind(signals.scl, lines, I2C_LINE_SCL);
        self.in_routes.bind(signals.sda, lines, I2C_LINE_SDA);
    }

    /// Bind a GP-SPI's SCK/MOSI/CS wire to every pad the output matrix can
    /// route it to — `signals` names the controller, [`SPI2_SIGNALS`] or
    /// [`SPI3_SIGNALS`]. Which pad is live at any moment is then decided by
    /// `FUNCn_OUT_SEL_CFG`, through the shared routing seam — exactly as for
    /// I²C above.
    ///
    /// A cell with a MISO line (the GP-SPI, which can be a master or a slave
    /// on a world `gpio_net`, `esp_gpspi_net`) also carries MISO out of a
    /// slave, and every line in through `FUNCn_IN_SEL_CFG`: SCK, MOSI and CS
    /// for a slave, MISO for a master. MISO starts as an input line, so a pad
    /// routed to it off a net shows what the outside holds there; see
    /// [`crate::peripherals::esp_gpspi_wire`].
    pub(crate) fn bind_spi_lines(
        &mut self,
        lines: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
        signals: SpiSignals,
    ) {
        use crate::peripherals::esp_gpspi_wire::{LINE_CS, LINE_MISO, LINE_MOSI, LINE_SCK};
        let with_miso = lines.names().len() > LINE_MISO;
        let line_of = [LINE_SCK, LINE_MOSI, LINE_CS, LINE_MISO];
        let count = if with_miso { 4 } else { 3 };
        for pin in 0..PAD_COUNT {
            for ((&sig, &line), &name) in signals
                .sigs
                .iter()
                .zip(&line_of)
                .zip(&signals.names)
                .take(count)
            {
                self.pad_routes.bind(lines, pin, Some(sig), line, name);
            }
        }
        if with_miso {
            for (&sig, &line) in signals.sigs.iter().zip(&line_of) {
                self.in_routes.bind(sig, lines, line);
            }
        }
    }

    /// `FUNCn_IN_SEL_CFG` of input signal `sig` (0 past the 256 signals).
    fn in_sel_word(&self, sig: u32) -> u32 {
        if sig > 255 {
            return 0;
        }
        self.reg(FUNC0_IN_SEL_CFG + u64::from(sig) * 4)
    }

    /// The level the outside holds on pad `pin` (GPIO0..48), if any: bank 1
    /// is bit `pin - 32` of `external_drive_mask[1]` / `external_levels[1]`.
    fn external_level(&self, pin: u8) -> Option<bool> {
        if pin >= PIN_COUNT {
            return None;
        }
        let (bank, mask) = Self::bank_bit(pin);
        (self.external_drive_mask[bank] & mask != 0)
            .then_some(self.external_levels[bank] & mask != 0)
    }

    /// After a register write or a pad joining a net: every peripheral input
    /// takes the outside level of the pad it now reads, and every wire line
    /// routed (in or out) to a net pad becomes a net line.
    fn sync_net_routes(&mut self) {
        if self.in_routes.is_empty() && self.net_pads == 0 {
            return;
        }
        let mut edges = Vec::new();
        {
            let in_sel = |sig: u32| self.in_sel_word(sig);
            self.in_routes.sync(
                in_sel,
                IN_SEL_LAYOUT,
                |pin| self.external_level(pin),
                &mut edges,
            );
            if self.net_pads != 0 {
                let net = self.net_pads;
                self.in_routes.mark_on_net(in_sel, IN_SEL_LAYOUT, |pin| {
                    pin < PIN_COUNT && net & (1u64 << pin) != 0
                });
                for pin in 0..PIN_COUNT {
                    if net & (1u64 << pin) == 0 {
                        continue;
                    }
                    if let Some((cell, line)) =
                        self.pad_routes.active_line(pin, |p| self.route_sel(p))
                    {
                        if !cell.on_net(line) {
                            cell.mark_on_net(line);
                        }
                    }
                }
            }
        }
        // Only a world net delivers these; off one they would pile up.
        if self.net_pads != 0 {
            self.wire_edges.extend(edges);
        }
    }

    /// Hand an outside level on `pin` to every input signal reading it.
    fn deliver_wire_input(&mut self, pin: u8) {
        if self.in_routes.is_empty() || self.net_pads == 0 {
            return;
        }
        let Some(level) = self.external_level(pin) else {
            return;
        };
        let mut edges = Vec::new();
        self.in_routes.deliver(
            pin,
            level,
            |sig| self.in_sel_word(sig),
            IN_SEL_LAYOUT,
            &mut edges,
        );
        self.wire_edges.extend(edges);
    }

    /// Bind the LEDC controller's eight channel outputs to every pad the output
    /// matrix can route them to (`LEDC_LS_SIG_OUT0..7`, 73..80) — what
    /// `ledc_channel_config` / `ledcAttach` programs into `FUNCn_OUT_SEL_CFG`.
    /// Which pad is live at any moment is then decided by that register,
    /// through the shared routing seam, as for SPI and UART.
    pub(crate) fn bind_ledc_lines(
        &mut self,
        lines: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
    ) {
        let names = crate::peripherals::esp32s3::ledc::LEDC_LINES;
        for pin in 0..PAD_COUNT {
            for (line, func) in names.iter().enumerate() {
                self.pad_routes
                    .bind(lines, pin, Some(SIG_LEDC_LS_OUT0 + line as u32), line, func);
            }
        }
    }

    /// Bind one UART's TX wire to every pad the output matrix can route it to.
    ///
    /// TX ONLY, for the reason `wire_rp2040_uart_pads` documents: nothing in the
    /// engine drives RX, so a bound RX pad would report a confident constant
    /// idle-high — worse than the GPIO-latch fallback, because it looks
    /// authoritative.
    pub(crate) fn bind_uart_tx_lines(
        &mut self,
        instance: usize,
        lines: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
    ) {
        let (signal, func) = match instance {
            0 => (SIG_U0TXD, "UART0_TX"),
            1 => (SIG_U1TXD, "UART1_TX"),
            2 => (SIG_U2TXD, "UART2_TX"),
            _ => return,
        };
        for pin in 0..PAD_COUNT {
            self.pad_routes.bind(
                lines,
                pin,
                Some(signal),
                crate::peripherals::uart::LINE_TX,
                func,
            );
        }
    }

    /// Every signal name bound to this port's pads, live or not — the
    /// bus-visibility reporting seam. See
    /// [`crate::peripherals::pad_routing::PadRoutes::bound_functions`] for why
    /// this is the static question and `func()` is the live one.
    pub(crate) fn bound_pad_functions(&self) -> Vec<&'static str> {
        self.pad_routes.bound_functions()
    }

    pub fn pads_for_output_signal(&self, signal_idx: u32) -> Vec<u8> {
        let want = signal_idx & OUT_SEL_MASK;
        (0..PAD_COUNT)
            .filter(|&pin| self.out_sel(pin) == Some(want))
            .collect()
    }

    /// Set the input level on `pin` (0..=48; GPIO32..48 land in `GPIO_IN1`
    /// at bit `pin - 32`). Used by tests, boards and stimulus generators.
    /// This is an *external drive*: it takes electrical priority over the
    /// pad's weak internal pull-up, so a button holding the pin low still
    /// reads 0 with `INPUT_PULLUP` configured.
    pub fn set_pin_input(&mut self, pin: u8, level: bool) {
        assert!(pin < PIN_COUNT, "set_pin_input: pin {pin} >= {PIN_COUNT}");
        let before = self.input_levels();
        let (bank, mask) = Self::bank_bit(pin);
        if level {
            self.external_levels[bank] |= mask;
        } else {
            self.external_levels[bank] &= !mask;
        }
        self.external_drive_mask[bank] |= mask;
        self.latch_input_edges(before);
        self.sync_rtc_inputs();
    }

    /// Wire the S3 IO_MUX's shared per-pad controls after both peripherals
    /// exist on the system bus.
    pub(crate) fn set_pad_controls(&mut self, controls: super::io_mux::PadControls) {
        self.pad_controls = Some(controls);
    }

    /// `FUN_WPU` per pad, split into the two GPIO input banks. Pads 49..53 have
    /// no `IO_MUX_GPIOn_REG` on the S3, so they never carry a pull-up here.
    fn io_mux_pullup_mask(&self) -> [u32; 2] {
        let Some(controls) = &self.pad_controls else {
            return [0; 2];
        };
        controls
            .read()
            .expect("ESP32-S3 IO_MUX pad controls poisoned")
            .iter()
            .enumerate()
            .fold([0u32; 2], |mut mask, (pin, word)| {
                if word & super::io_mux::FUN_WPU != 0 {
                    if pin < 32 {
                        mask[0] |= 1u32 << pin;
                    } else {
                        mask[1] |= 1u32 << (pin - 32);
                    }
                }
                mask
            })
    }

    /// `FUN_IE` per pad, split into the two GPIO input banks. A pad with no
    /// `IO_MUX_GPIOn_REG` (49..53), or a GPIO with no IO_MUX wired, has no
    /// input-buffer control to model and counts as enabled.
    fn io_mux_input_enable_mask(&self) -> [u32; 2] {
        let Some(controls) = &self.pad_controls else {
            return [u32::MAX, BANK1_MASK];
        };
        let controls = controls
            .read()
            .expect("ESP32-S3 IO_MUX pad controls poisoned");
        (0..PAD_COUNT).fold([0u32; 2], |mut mask, pin| {
            let enabled = controls
                .get(pin as usize)
                .is_none_or(|word| word & super::io_mux::FUN_IE != 0);
            if enabled {
                mask[(pin / 32) as usize] |= 1u32 << (pin % 32);
            }
            mask
        })
    }

    /// Level the pad's own output driver forces, or `None` while the driver
    /// is off (or released, see `released_held_pad`).
    fn driven_level(&self, pin: u8) -> Option<bool> {
        let bit = 1u32 << (pin % 32);
        let (enable, out) = if pin < 32 {
            (self.enable, self.out)
        } else {
            (self.reg(ENABLE1), self.out1)
        };
        if enable & bit == 0 {
            return None;
        }
        // Output matrix: a pad handed to a peripheral carries that
        // peripheral's wire, not the GPIO_OUT latch; a line the peripheral
        // does not drive right now (released open drain, a deselected SPI
        // slave's MISO) leaves the pad released. The routed line decides
        // before `released_held_pad`, which is about the GPIO_OUT latch.
        if let Some((cell, line)) = self.pad_routes.active_line(pin, |p| self.route_sel(p)) {
            return cell.drives(line).then(|| cell.level(line));
        }
        if self.released_held_pad(pin) {
            return None;
        }
        Some(out & bit != 0)
    }

    /// Firmware-visible input word for `bank` (0 = `IN`/GPIO0..31,
    /// 1 = `IN1`/GPIO32..53). An explicit external drive always beats a weak
    /// internal pull-up; otherwise the raw IO_MUX `FUN_WPU` bit supplies the
    /// released level, including its SVD-defined cold reset. Without the
    /// pull-up term a released `INPUT_PULLUP` pin reads 0 and every
    /// button-to-GND lab reads permanently pressed. A pad whose output driver
    /// is on and whose input buffer (`FUN_IE`) is enabled samples the level it
    /// drives itself, so `digitalRead()` on an OUTPUT pin reads it back.
    fn effective_input(&self, bank: usize) -> u32 {
        let valid = if bank == 0 { u32::MAX } else { BANK1_MASK };
        let mut input = (self.external_levels[bank] & self.external_drive_mask[bank])
            | (self.io_mux_pullup_mask()[bank] & !self.external_drive_mask[bank]);
        let ie = self.io_mux_input_enable_mask()[bank];
        for bit in 0..32u8 {
            let mask = 1u32 << bit;
            if ie & mask == 0 || valid & mask == 0 {
                continue;
            }
            match self.driven_level(bank as u8 * 32 + bit) {
                Some(true) => input |= mask,
                Some(false) => input &= !mask,
                None => {}
            }
        }
        // A pad the RTC IO MUX owns reads what its input buffer passes on
        // (the RTC `FUN_IE`, the RTC output stage and pulls): the digital
        // input path stays wired to the pad (S3 TRM Figure 6.3-1).
        if let Some(rtc) = &self.rtc {
            let v = rtc.view();
            let mut owned = (v.rtc >> (32 * bank)) as u32 & valid;
            while owned != 0 {
                let bit = owned.trailing_zeros();
                owned &= owned - 1;
                let pin = bank as u8 * 32 + bit as u8;
                let ext = match self.external_level(pin) {
                    Some(level) => External::Level(level),
                    None => External::Released,
                };
                let stored = self.external_levels[bank] & (1 << bit) != 0;
                if v.input(pin, ext, stored) {
                    input |= 1 << bit;
                } else {
                    input &= !(1 << bit);
                }
            }
        }
        input & valid
    }

    /// Internal: apply a new `out` value, fire observers for each
    /// flipped bit.
    fn apply_out(&mut self, new_out: u32) {
        let old = self.out;
        let new = new_out;
        self.out = new;
        let diff = old ^ new;
        if diff == 0 {
            return;
        }
        for pin in 0u8..32 {
            let mask = 1u32 << pin;
            if diff & mask != 0 {
                let from = old & mask != 0;
                let to = new & mask != 0;
                for obs in &self.observers {
                    obs.on_pin_change(pin, from, to, self.stamp_cycle());
                }
            }
        }
    }

    /// Internal: apply a new bank-1 `out1` value (masked to [`BANK1_MASK`]),
    /// firing observers for each flipped bit as `pin = 32 + bit`. Mirrors
    /// [`apply_out`] exactly — same `diff == 0` early-out, same `sim_cycle`
    /// stamp — so a GPIO32..53 pad transition (register write or peripheral
    /// drive) reaches observers identically to a bank-0 one.
    fn apply_out1(&mut self, new_out1: u32) {
        let old = self.out1;
        let new = new_out1 & BANK1_MASK;
        self.out1 = new;
        let diff = old ^ new;
        if diff == 0 {
            return;
        }
        for bit in 0u8..22 {
            let mask = 1u32 << bit;
            if diff & mask != 0 {
                let from = old & mask != 0;
                let to = new & mask != 0;
                let pin = 32 + bit;
                for obs in &self.observers {
                    obs.on_pin_change(pin, from, to, self.stamp_cycle());
                }
            }
        }
    }

    /// Architected register-file read; holes read 0.
    fn reg(&self, off: u64) -> u32 {
        let w = (off / 4) as usize;
        if w < NWORDS && spec(w).is_some() {
            self.regs[w]
        } else {
            0
        }
    }

    /// Masked store into an architected register; no-op on holes and on
    /// fully read-only registers (`wmask == 0`).
    fn set_reg_masked(&mut self, off: u64, value: u32) {
        let w = (off / 4) as usize;
        if w < NWORDS {
            if let Some((_, wmask)) = spec(w) {
                self.regs[w] = (self.regs[w] & !wmask) | (value & wmask);
                if (FUNC0_OUT_SEL_CFG..=FUNC53_OUT_SEL_CFG).contains(&off) {
                    let pad = ((off - FUNC0_OUT_SEL_CFG) / 4) as u8;
                    self.out_sel_view.set(pad, self.regs[w] & OUT_SEL_MASK);
                }
            }
        }
    }

    /// The live output-matrix view (see [`OutSelView`]), for the bus to hand
    /// to the I²C controllers at wiring time.
    pub fn out_sel_view(&self) -> Arc<OutSelView> {
        self.out_sel_view.clone()
    }

    /// Internal: read a 32-bit register at the given word-aligned offset.
    fn read_word(&self, word_off: u64) -> u32 {
        match word_off {
            // W1TS/W1TC views read back the primary register's value.
            OUT | OUT_W1TS | OUT_W1TC => self.out,
            ENABLE | ENABLE_W1TS | ENABLE_W1TC => self.enable,
            IN => self.effective_input(0),
            IN1 => self.effective_input(1),
            // OUT1 and its W1TS/W1TC views read the behavioral bank-1 latch.
            OUT1 | OUT1_W1TS | OUT1_W1TC => self.out1,
            ENABLE1_W1TS | ENABLE1_W1TC => self.reg(ENABLE1),
            STATUS_W1TS | STATUS_W1TC => self.reg(STATUS),
            // GPIO_PCPU_INT / GPIO_PCPU_NMI_INT: the pending pins with this
            // CPU's INT_ENA bit set, and their bank-1 twins.
            PCPU_INT => self.cpu_int(13),
            PCPU_NMI_INT => self.cpu_int(14),
            PCPU_INT1 => self.cpu_int_bank(1, 13),
            PCPU_NMI_INT1 => self.cpu_int_bank(1, 14),
            STATUS1_W1TS | STATUS1_W1TC => self.reg(STATUS1),
            // Everything else (incl. STRAP, IN1, PINn, FUNCn_*_SEL_CFG)
            // is served by the register file; holes read 0.
            off => self.reg(off),
        }
    }

    /// Internal: write a 32-bit value to the given word-aligned offset.
    fn write_word(&mut self, word_off: u64, value: u32) {
        match word_off {
            OUT => self.apply_out(value),
            OUT_W1TS => self.apply_out(self.out | value),
            OUT_W1TC => self.apply_out(self.out & !value),
            ENABLE => self.enable = value,
            ENABLE_W1TS => self.enable |= value,
            ENABLE_W1TC => self.enable &= !value,
            // The SVD marks IN/IN1.DATA_NEXT read-write: a write stores into
            // the same cell `set_pin_input` drives (the TRM documents the
            // registers as RO on silicon; firmware never writes them). It
            // asserts the whole bank as an external drive so the written word
            // reads back exactly, pull-ups included.
            IN => {
                self.external_levels[0] = value;
                self.external_drive_mask[0] = u32::MAX;
            }
            IN1 => {
                self.external_levels[1] = value & BANK1_MASK;
                self.external_drive_mask[1] = BANK1_MASK;
            }
            // OUT1 (bank-1 output latch) routes through apply_out1 so GPIO32..53
            // pad transitions fire observers, mirroring the bank-0 OUT path.
            OUT1 => self.apply_out1(value),
            OUT1_W1TS => self.apply_out1(self.out1 | value),
            OUT1_W1TC => self.apply_out1(self.out1 & !value),
            // Second-bank W1TS/W1TC arithmetic targets the primary register;
            // the spec wmask confines the effect to the architected bits.
            ENABLE1_W1TS => self.set_reg_masked(ENABLE1, self.reg(ENABLE1) | value),
            ENABLE1_W1TC => self.set_reg_masked(ENABLE1, self.reg(ENABLE1) & !value),
            STATUS_W1TS => self.set_reg_masked(STATUS, self.reg(STATUS) | value),
            STATUS_W1TC => self.set_reg_masked(STATUS, self.reg(STATUS) & !value),
            STATUS1_W1TS => self.set_reg_masked(STATUS1, self.reg(STATUS1) | value),
            STATUS1_W1TC => self.set_reg_masked(STATUS1, self.reg(STATUS1) & !value),
            // PIN0..31: masked storage + keep the behavioral int_type /
            // int_ena fields in sync (bits [9:7] / bit 13 per TRM §5.5).
            off @ PIN0..=PIN31 => {
                self.set_reg_masked(off, value);
                let stored = self.reg(off);
                let pin = ((off - PIN0) / 4) as usize;
                self.int_type[pin] = ((stored >> 7) & 0x7) as u8;
                if (stored >> 13) & 1 != 0 {
                    self.int_enable |= 1u32 << pin;
                } else {
                    self.int_enable &= !(1u32 << pin);
                }
            }
            // Everything else: masked store into the architected register;
            // RO registers (incl. STRAP) and holes ignore writes entirely.
            off => self.set_reg_masked(off, value),
        }
    }

    /// A register store, then the GPIO interrupts it caused: an `IN` write
    /// moving a pad, a level-type pin re-armed by `STATUS_W1TC` or a `PINn`
    /// write.
    fn write_word_latching(&mut self, word_off: u64, value: u32) {
        let before = self.input_levels();
        self.write_word(word_off, value);
        self.latch_input_edges(before);
    }

    fn write_inner(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word_off = offset & !3;
        let byte_off = (offset & 3) * 8;
        // For W1TS, the existing word in the peripheral is read through
        // `read_word` which returns the primary register's value — so an
        // R-M-W byte write to OUT_W1TS at offset 0x08 byte 0 with value 0x04
        // becomes: word = OUT, word.byte0 = 0x04, then write_word(0x08, word)
        // sets bit 2 of OUT (OR-ing the current value back in is idempotent).
        // W1TC must merge against 0 instead: folding the current register
        // value into the unwritten bytes would clear every bit set there.
        let mut word = match word_off {
            OUT_W1TC | OUT1_W1TC | ENABLE_W1TC | ENABLE1_W1TC | STATUS_W1TC | STATUS1_W1TC => 0,
            off => self.read_word(off),
        };
        word &= !(0xFFu32 << byte_off);
        word |= (value as u32) << byte_off;
        self.write_word_latching(word_off, word);
        // A routing write may have moved an input signal to another pad.
        if matches!(word_off, FUNC0_IN_SEL_CFG..=FUNC53_OUT_SEL_CFG | ENABLE..=ENABLE1_W1TC) {
            self.sync_net_routes();
        }
        Ok(())
    }
}

impl std::fmt::Debug for Esp32s3Gpio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Esp32s3Gpio(enable=0x{:08x} out=0x{:08x} in=0x{:08x} cycle={} obs={})",
            self.enable,
            self.out,
            self.effective_input(0),
            self.cycle,
            self.observers.len(),
        )
    }
}

impl Default for Esp32s3Gpio {
    fn default() -> Self {
        Self::new()
    }
}

/// The pin interface covers the package's pads, GPIO0..48 ([`PIN_COUNT`]):
/// bank 0 through `OUT` / `ENABLE` / `IN`, bank 1 (GPIO32..48) through
/// `OUT1` / `ENABLE1` / `IN1` at bit `pin - 32`.
impl PinPort for Esp32s3Gpio {
    fn pin_count(&self) -> u8 {
        PIN_COUNT
    }

    fn driver(&self, pin: u8) -> Option<crate::pins::PadDriver> {
        self.pad_driver(pin)
    }

    fn external(&self, pin: u8) -> External {
        match self.external_level(pin) {
            Some(level) => External::Level(level),
            None => External::Released,
        }
    }

    /// A level is an external drive with authority over the IO_MUX pull-up
    /// (`set_pin_input`); releasing hands the pad back to the pull-up. An
    /// input change latches `GPIO_STATUS` per `INT_TYPE`, and the four-state
    /// observers see it.
    fn set_external(&mut self, pin: u8, ext: External) -> Option<InputChange> {
        if pin >= PIN_COUNT {
            return None;
        }
        let (bank, mask) = Self::bank_bit(pin);
        let before = self.effective_input(bank);
        let states = self.state_snapshot();
        self.mutate_pads(|g| match ext {
            External::Level(level) => g.set_pin_input(pin, level),
            External::Released => {
                let latch_before = g.input_levels();
                g.external_drive_mask[bank] &= !mask;
                g.latch_input_edges(latch_before);
                g.sync_rtc_inputs();
            }
        });
        self.state_report(states);
        self.deliver_wire_input(pin);
        Some(InputChange {
            before: before & mask != 0,
            after: self.effective_input(bank) & mask != 0,
        })
    }

    /// `pin` joined a world `gpio_net`: a wire line routed to it (now, or
    /// whenever firmware routes one) shares a wire with other chips.
    fn join_wire(&mut self, pin: u8) {
        if pin < PIN_COUNT {
            self.net_pads |= 1u64 << pin;
            crate::pins::watch_begin(self);
            self.sync_net_routes();
            crate::pins::watch_end(self);
        }
    }

    fn input(&self, pin: u8) -> Option<bool> {
        Peripheral::read_gpio_input(self, pin)
    }

    /// The model's probe level (`read_gpio_pad`): a routed pad reads its
    /// peripheral's wire, an enabled pad its latch, any other `GPIO_IN`.
    fn level(&self, pin: u8) -> Option<bool> {
        Peripheral::read_gpio_pad(self, pin)
    }

    fn install_watch(&mut self, watch: Option<crate::pins::PadWatch>) -> bool {
        match watch {
            None => {
                self.watch = None;
                self.pad_routes.clear_taps();
            }
            Some(watch) => {
                self.watch = Some(watch);
                // Seeded stale so the sync below always installs the current
                // routing into the wire.
                self.pad_routes.invalidate_registrations();
                self.sync_i2c_line_taps();
            }
        }
        true
    }

    fn take_watch(&mut self) -> Option<crate::pins::PadWatch> {
        self.watch.take()
    }

    fn put_watch(&mut self, watch: crate::pins::PadWatch) {
        self.watch = Some(watch);
    }

    fn routes_changed(&mut self) {
        self.sync_i2c_line_taps();
    }
}

impl Peripheral for Esp32s3Gpio {
    fn gpio_register_banks(&self) -> &[crate::peripherals::gpio::GpioRegisterBank] {
        use crate::peripherals::gpio::GpioRegisterBank;
        // ESP32-S3 GPIO_IN/IN1 and GPIO_OUT/OUT1. PIN_COUNT bounds the
        // modelled pad space; bank 1 must never alias bank 0.
        &[
            GpioRegisterBank {
                first_pad: 0,
                pad_count: 32,
                input: 0x3c,
                output: 0x04,
            },
            GpioRegisterBank {
                first_pad: 32,
                pad_count: PIN_COUNT - 32,
                input: 0x40,
                output: 0x10,
            },
        ]
    }

    fn register_esp_gpio_observer(
        &mut self,
        observer: std::sync::Arc<dyn crate::peripherals::device::GpioObserver>,
    ) -> bool {
        self.add_observer(observer);
        true
    }

    fn pads_for_output_signal(&self, signal_idx: u32) -> Vec<u8> {
        Esp32s3Gpio::pads_for_output_signal(self, signal_idx)
    }

    fn drive_pad_output(&mut self, pin: u8, level: bool) -> bool {
        Esp32s3Gpio::drive_pad_output(self, pin, level)
    }

    // Inert walk: pin level changes are write-settled; tick() only advances an
    // observer cycle stamp. When the walk is deleted, stamps come from the
    // attached cycle clock (stamp_cycle). bus_tick consumers (RMT) use
    // drive_pad_output independently.
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let word_off = offset & !3;
        let byte_off = (offset & 3) * 8;
        let word = self.read_word(word_off);
        Ok(((word >> byte_off) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let states = self.state_snapshot();
        let result = self.mutate_pads(|g| g.write_inner(offset, value));
        self.sync_rtc_inputs();
        self.state_report(states);
        result
    }

    fn tick(&mut self) -> PeripheralTickResult {
        self.cycle = self.cycle.wrapping_add(1);
        PeripheralTickResult::default()
    }

    fn read_gpio_input(&self, pin: u8) -> Option<bool> {
        if pin >= PIN_COUNT {
            return None;
        }
        let (bank, mask) = Self::bank_bit(pin);
        Some((self.effective_input(bank) & mask) != 0)
    }

    fn read_gpio_output(&self, pin: u8) -> Option<bool> {
        if pin >= PIN_COUNT {
            return None;
        }
        let (bank, mask) = Self::bank_bit(pin);
        Some((self.out_enable(bank).0 & mask) != 0)
    }

    fn pins(&self) -> Option<&dyn PinPort> {
        Some(self)
    }

    fn pins_mut(&mut self) -> Option<&mut dyn PinPort> {
        Some(self)
    }

    fn read_gpio_pad(&self, pin: u8) -> Option<bool> {
        if pin >= PIN_COUNT {
            return None;
        }
        let (bank, mask) = Self::bank_bit(pin);
        // A pad the RTC IO MUX owns: its RTC output stage against the
        // outside. The wire, not `GPIO_IN`: a probe sees a driven pad whose
        // `FUN_IE` is off.
        if let Some(rtc) = self.rtc.as_ref().filter(|_| self.in_rtc(pin)) {
            let ext = match self.external_level(pin) {
                Some(level) => External::Level(level),
                None => External::Released,
            };
            return Some(
                rtc.view()
                    .wire_level(pin, ext, self.external_levels[bank] & mask != 0),
            );
        }
        // A pad the output matrix hands to the I²C controller is driven by
        // that controller's wire, not by the GPIO_OUT latch — read the level
        // it publishes (see `crate::peripherals::pad_lines`). Without this the
        // pad reports the idle latch and an analyzer clipped here sees a flat
        // line while the bus is busy.
        if let Some((cell, line)) = self.pad_routes.active_line(pin, |p| self.route_sel(p)) {
            if cell.drives(line) {
                return Some(cell.level(line));
            }
            return Some(self.effective_input(bank) & mask != 0);
        }
        // ENABLE is the output driver: enabled pins show the OUT latch,
        // everything else shows the (externally driven) input level. A pad
        // in open drain holding a 1 that the outside holds is released and
        // shows the wire.
        Some(
            self.driven_level(pin)
                .unwrap_or_else(|| (self.effective_input(bank) & mask) != 0),
        )
    }

    /// The ESP32-S2 RMT's channel outputs, the same way LEDC's are bound
    /// ([`Self::bind_ledc_lines`]): every pad, live while `FUNCn_OUT_SEL`
    /// selects the line's signal. The pad, not the `GPIO_OUT` latch, carries
    /// the waveform, as on silicon.
    fn bind_matrix_output_lines(
        &mut self,
        first_signal: u32,
        lines: &std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
    ) -> bool {
        for pin in 0..PAD_COUNT {
            for (line, func) in lines.names().iter().enumerate() {
                self.pad_routes
                    .bind(lines, pin, Some(first_signal + line as u32), line, func);
            }
        }
        true
    }

    fn gpio_routing(&self, pin: u8) -> Option<crate::peripherals::gpio::GpioRouting> {
        use crate::peripherals::gpio::{GpioMode, GpioRouting};
        if pin >= PAD_COUNT {
            return None;
        }
        // A pad the RTC IO MUX owns is an RTC GPIO, whatever GPIO_ENABLE and
        // the matrix say.
        if let Some(rtc) = self.rtc.as_ref().filter(|_| self.in_rtc(pin)) {
            let v = rtc.view();
            return Some(GpioRouting {
                mode: if v.drive & (1u64 << pin) != 0 {
                    GpioMode::Output
                } else {
                    GpioMode::Input
                },
                func: rtc.rtc_channel(pin).map(|n| format!("RTC_GPIO{n}")),
            });
        }
        // Output driver enable lives in ENABLE (bank 0) / ENABLE1 (bank 1).
        let enabled = if pin < 32 {
            (self.enable & (1u32 << pin)) != 0
        } else {
            (self.reg(ENABLE1) & (1u32 << (pin - 32))) != 0
        };
        if !enabled {
            return Some(GpioRouting {
                mode: GpioMode::Input,
                func: None,
            });
        }
        // Output enabled: consult the GPIO-matrix output selector. The reset
        // sentinel (SIG_GPIO_OUT) means the pad is a plain GPIO output driven by
        // the OUT latch; any other index is a routed peripheral signal (e.g. an
        // RMT channel) → report it as an alternate function, naming it when known.
        match self.out_sel(pin) {
            Some(SIG_GPIO_OUT) | None => Some(GpioRouting {
                mode: GpioMode::Output,
                func: None,
            }),
            Some(sig) => Some(GpioRouting {
                mode: GpioMode::Af,
                func: s3_out_signal_name(sig).map(String::from),
            }),
        }
    }

    /// A scheduler peripheral only so the interrupt matrix polls its GPIO
    /// line (`matrix_irq_sources_into`); it schedules nothing but one event
    /// per change of that line, which is what re-derives the matrix on a
    /// walk-free bus after an edge from outside.
    fn uses_scheduler(&self) -> bool {
        true
    }

    fn matrix_irq_sources_into(&self, out: &mut Vec<u32>) {
        if self.irq_line() {
            out.push(GPIO_INTR_SOURCE);
        }
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        let level = self.irq_line();
        self.irq_watch
            .take(level)
            .map(|token| vec![(0, token)])
            .unwrap_or_default()
    }

    fn take_wire_input_edges(&mut self) -> Vec<crate::peripherals::pad_lines::WireInputEdge> {
        std::mem::take(&mut self.wire_edges)
    }

    /// The S3 RTC IO MUX (RTC_GPIOn = GPIOn, n = 0..21). Refuses the
    /// classic part's.
    fn attach_rtc_io_pads(&mut self, pads: Arc<crate::peripherals::esp_rtc_io::RtcIoPads>) -> bool {
        if pads.chip() != crate::peripherals::esp_rtc_io::RtcChip::Esp32s3 {
            return false;
        }
        self.rtc = Some(pads);
        self.sync_rtc_inputs();
        true
    }

    /// A `MUX_SEL` write may have handed a pad back to the matrix (or taken
    /// it): re-mark net lines and re-route inputs as a routing write does,
    /// and tell the RTC side what `GPIO_IN` reads now.
    fn rtc_io_written(&mut self) {
        self.sync_net_routes();
        self.sync_rtc_inputs();
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The S3 numbering: `I2CEXT0_SCL` is matrix signal 89 and
    /// `FUNCn_IN_SEL_CFG.SEL` is bit 7. A pad routed out and back in to it
    /// becomes a net line when it joins a net, drives what the line drives,
    /// and hands the level the net presents to the controller.
    #[test]
    fn a_pad_routed_to_i2c_scl_carries_the_line_both_ways() {
        use crate::peripherals::pad_lines::LineDrive;
        let wire = crate::peripherals::esp32s3::i2c::Esp32s3I2c::new().pad_lines_arc();
        let mut g = Esp32s3Gpio::new();
        g.bind_i2c_lines(&wire, I2C0_SIGNALS);
        write_u32(&mut g, FUNC0_OUT_SEL_CFG + 4 * 9, 89);
        write_u32(&mut g, ENABLE_W1TS, 1 << 9);
        g.join_wire(9);
        assert!(wire.on_net(0), "routed out to a net pad: a net line");
        assert_eq!(wire.mode(0), LineDrive::OpenDrain);
        g.set_external(9, External::Level(false));
        assert!(g.take_wire_input_edges().is_empty(), "not routed in yet");
        write_u32(&mut g, FUNC0_IN_SEL_CFG + 4 * 89, (1 << 7) | 9);
        let edges = g.take_wire_input_edges();
        assert_eq!(edges.len(), 1, "the routed input takes the pad's level");
        assert_eq!((edges[0].line, edges[0].level), (0, false));
        g.set_external(9, External::Level(true));
        let edges = g.take_wire_input_edges();
        assert_eq!((edges[0].line, edges[0].level), (0, true));
        // Released (open drain, high): the pad drives nothing; pulled low by
        // the line: it drives low.
        assert_eq!(g.driver(9).unwrap().out, crate::pins::Out::Off);
        wire.drive_line(0, LineDrive::OpenDrain, false);
        assert_eq!(g.driver(9).unwrap().out, crate::pins::Out::Low);
    }

    /// Simple recording observer for tests.
    #[derive(Debug, Default)]
    struct TestObserver {
        events: Mutex<Vec<(u8, bool, bool, u64)>>,
    }

    impl GpioObserver for TestObserver {
        fn on_pin_change(&self, pin: u8, from: bool, to: bool, sim_cycle: u64) {
            self.events.lock().unwrap().push((pin, from, to, sim_cycle));
        }
    }

    #[derive(Debug, Default)]
    struct StateObserver {
        events: Mutex<Vec<(u8, char, char)>>,
    }

    impl GpioObserver for StateObserver {
        fn on_pin_change(&self, _: u8, _: bool, _: bool, _: u64) {}
        fn on_pin_state_change(
            &self,
            pin: u8,
            _from: bool,
            _to: bool,
            from_state: crate::logic_capture::PadState,
            to_state: crate::logic_capture::PadState,
            _cycle: u64,
        ) {
            self.events
                .lock()
                .unwrap()
                .push((pin, from_state.as_char(), to_state.as_char()));
        }
    }

    #[test]
    fn four_state_observer_sees_enable_release_as_high_z_and_a_fight_as_x() {
        let mut g = Esp32s3Gpio::new();
        let obs = Arc::new(StateObserver::default());
        g.add_observer(obs.clone());
        write_u32(&mut g, ENABLE, 1 << 4); // GPIO4 output, OUT=0: z -> 0
        write_u32(&mut g, OUT, 1 << 4); // 0 -> 1
        assert!(g.set_gpio_input(4, false)); // external low vs driven high: x
        write_u32(&mut g, ENABLE, 0); // released: the external driver wins -> 0
        let ev = obs.events.lock().unwrap().clone();
        assert_eq!(
            ev,
            vec![(4, 'z', '0'), (4, '0', '1'), (4, '1', 'x'), (4, 'x', '0')]
        );
        assert_eq!(
            <Esp32s3Gpio as Peripheral>::read_gpio_pad_drive(&g, 5),
            Some(crate::logic_capture::PadDrive::HighZ),
            "an untouched pad is undriven"
        );
    }

    fn write_u32(g: &mut Esp32s3Gpio, off: u64, val: u32) {
        for byte in 0..4u64 {
            g.write(off + byte, ((val >> (byte * 8)) & 0xFF) as u8)
                .unwrap();
        }
    }

    fn read_u32(g: &Esp32s3Gpio, off: u64) -> u32 {
        let mut read = 0u32;
        for byte in 0..4u64 {
            read |= (g.read(off + byte).unwrap() as u32) << (byte * 8);
        }
        read
    }

    #[test]
    fn out_w1ts_sets_bit_and_fires_observer() {
        let mut g = Esp32s3Gpio::new();
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());

        // Write 0x04 (set bit 2) to OUT_W1TS at offset 0x08.
        // Use byte-level writes (the bus path).
        g.write(0x08, 0x04).unwrap();
        // Higher bytes are 0 — no-op, but they go through write_word too.
        g.write(0x09, 0x00).unwrap();
        g.write(0x0A, 0x00).unwrap();
        g.write(0x0B, 0x00).unwrap();

        assert_eq!(g.out & 0x04, 0x04, "OUT bit 2 must be set");
        let events = obs.events.lock().unwrap();
        assert!(
            events.iter().any(|&(p, f, t, _)| p == 2 && !f && t),
            "expected pin 2 0->1 transition; events: {events:?}"
        );
    }

    #[test]
    fn out_w1tc_clears_bit_and_fires_observer() {
        let mut g = Esp32s3Gpio::new();
        // Pre-set OUT bit 2.
        g.apply_out(0x04);
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());

        // Write 0x04 to OUT_W1TC at offset 0x0C.
        g.write(0x0C, 0x04).unwrap();
        g.write(0x0D, 0x00).unwrap();
        g.write(0x0E, 0x00).unwrap();
        g.write(0x0F, 0x00).unwrap();

        assert_eq!(g.out & 0x04, 0, "OUT bit 2 must be cleared");
        let events = obs.events.lock().unwrap();
        assert!(
            events.iter().any(|&(p, f, t, _)| p == 2 && f && !t),
            "expected pin 2 1->0 transition; events: {events:?}"
        );
    }

    #[test]
    fn direct_out_write_fires_observer_for_each_changed_bit() {
        let mut g = Esp32s3Gpio::new();
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());

        // Direct word-write to OUT setting bits 0, 5, 7 simultaneously.
        let val = (1u32 << 0) | (1u32 << 5) | (1u32 << 7);
        write_u32(&mut g, 0x04, val);

        let events = obs.events.lock().unwrap();
        let pins_set: Vec<u8> = events
            .iter()
            .filter(|&&(_, f, t, _)| !f && t)
            .map(|&(p, _, _, _)| p)
            .collect();
        assert!(pins_set.contains(&0), "pin 0 should have transitioned");
        assert!(pins_set.contains(&5), "pin 5 should have transitioned");
        assert!(pins_set.contains(&7), "pin 7 should have transitioned");
    }

    #[test]
    fn writing_same_value_does_not_fire_observer() {
        let mut g = Esp32s3Gpio::new();
        g.apply_out(0x04);
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());

        // Write OUT_W1TS bit 2 (already set).
        write_u32(&mut g, 0x08, 0x04);

        assert!(
            obs.events.lock().unwrap().is_empty(),
            "no observer event for unchanged bits"
        );
    }

    #[test]
    fn enable_w1ts_sets_enable_bit() {
        let mut g = Esp32s3Gpio::new();
        write_u32(&mut g, 0x24, 0x04);
        assert_eq!(g.enable & 0x04, 0x04);
    }

    #[test]
    fn enable_w1tc_clears_enable_bit() {
        let mut g = Esp32s3Gpio::new();
        g.enable = 0x04;
        write_u32(&mut g, 0x28, 0x04);
        assert_eq!(g.enable & 0x04, 0);
    }

    #[test]
    fn pin_reg_round_trips_int_type_and_int_ena() {
        let mut g = Esp32s3Gpio::new();
        // For pin 5: int_type = 3 (any-edge), int_ena (bit 13) = 1.
        // Word value: (3 << 7) | (1 << 13) = 0x180 | 0x2000 = 0x2180.
        let off = 0x74 + 5 * 4;
        let val = (3u32 << 7) | (1u32 << 13);
        write_u32(&mut g, off, val);
        assert_eq!(read_u32(&g, off), val, "PIN5_REG round-trip mismatch");
        assert_eq!(g.int_type[5], 3);
        assert_eq!(g.int_enable & (1u32 << 5), 1u32 << 5);
    }

    #[test]
    fn cycle_increments_each_tick_and_observer_sees_it() {
        let mut g = Esp32s3Gpio::new();
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());
        // Tick 5 times to advance cycle.
        for _ in 0..5 {
            g.tick();
        }
        // Now flip pin 0.
        write_u32(&mut g, 0x04, 0x01);

        let events = obs.events.lock().unwrap();
        let evt = events
            .iter()
            .find(|&&(p, _, _, _)| p == 0)
            .expect("pin 0 evt");
        assert_eq!(evt.3, 5, "cycle stamp must be 5 after 5 ticks");
    }

    #[test]
    fn multiple_observers_all_get_notified() {
        let mut g = Esp32s3Gpio::new();
        let a = Arc::new(TestObserver::default());
        let b = Arc::new(TestObserver::default());
        g.add_observer(a.clone());
        g.add_observer(b.clone());
        write_u32(&mut g, 0x08, 0x01);
        assert_eq!(a.events.lock().unwrap().len(), 1);
        assert_eq!(b.events.lock().unwrap().len(), 1);
    }

    // ── register-file slice ──────────────────────────────────────────────

    #[test]
    fn reset_defaults_seeded() {
        let g = Esp32s3Gpio::new();
        // STRAP keeps the silicon-captured SPI_FAST_FLASH_BOOT value.
        assert_eq!(read_u32(&g, STRAP), 0x0000_0008);
        // FUNCn_OUT_SEL_CFG resets to 0x100 (GPIO-matrix bypass) across the
        // whole array — spot-check first, middle, last members.
        assert_eq!(read_u32(&g, FUNC0_OUT_SEL_CFG), 0x0000_0100);
        assert_eq!(read_u32(&g, FUNC0_OUT_SEL_CFG + 26 * 4), 0x0000_0100);
        assert_eq!(read_u32(&g, FUNC53_OUT_SEL_CFG), 0x0000_0100);
        assert_eq!(read_u32(&g, CLOCK_GATE), 0x0000_0001);
        assert_eq!(read_u32(&g, REG_DATE), 0x0190_7040);
        // Zero-reset members of the arrays.
        assert_eq!(read_u32(&g, PIN53), 0);
        assert_eq!(read_u32(&g, FUNC255_IN_SEL_CFG), 0);
    }

    #[test]
    fn config_registers_store_under_write_mask() {
        let mut g = Esp32s3Gpio::new();
        // BT_SELECT is fully writable.
        write_u32(&mut g, BT_SELECT, 0x1234_5678);
        assert_eq!(read_u32(&g, BT_SELECT), 0x1234_5678);
        // SDIO_SELECT: only [7:0] writable.
        write_u32(&mut g, SDIO_SELECT, 0xFFFF_FFFF);
        assert_eq!(read_u32(&g, SDIO_SELECT), 0x0000_00FF);
        // PINn array members store only the architected bits (incl. n > 31).
        write_u32(&mut g, PIN53, 0xFFFF_FFFF);
        assert_eq!(read_u32(&g, PIN53), PIN_WMASK);
        // FUNCn_IN_SEL_CFG: [7:0] writable, array spot-checks.
        write_u32(&mut g, FUNC0_IN_SEL_CFG, 0xFFFF_FFFF);
        assert_eq!(read_u32(&g, FUNC0_IN_SEL_CFG), 0x0000_00FF);
        write_u32(&mut g, FUNC255_IN_SEL_CFG, 0xDEAD_BEA7);
        assert_eq!(read_u32(&g, FUNC255_IN_SEL_CFG), 0x0000_00A7);
        // FUNCn_OUT_SEL_CFG: [11:0] writable.
        write_u32(&mut g, FUNC53_OUT_SEL_CFG, 0xFFFF_FFFF);
        assert_eq!(read_u32(&g, FUNC53_OUT_SEL_CFG), 0x0000_0FFF);
        // CLOCK_GATE: bit 0 only.
        write_u32(&mut g, CLOCK_GATE, 0xFFFF_FFFE);
        assert_eq!(read_u32(&g, CLOCK_GATE), 0);
        write_u32(&mut g, CLOCK_GATE, 1);
        assert_eq!(read_u32(&g, CLOCK_GATE), 1);
    }

    #[test]
    fn bank1_out_enable_w1ts_w1tc_arithmetic() {
        let mut g = Esp32s3Gpio::new();
        // OUT1: set bits via W1TS, clear via W1TC; 22-bit mask applies.
        write_u32(&mut g, OUT1_W1TS, 0xFFFF_FFFF);
        assert_eq!(read_u32(&g, OUT1), BANK1_MASK);
        assert_eq!(read_u32(&g, OUT1_W1TS), BANK1_MASK, "W1TS reads OUT1");
        write_u32(&mut g, OUT1_W1TC, 0x0000_0005);
        assert_eq!(read_u32(&g, OUT1), BANK1_MASK & !0x5);
        write_u32(&mut g, OUT1, 0);
        assert_eq!(read_u32(&g, OUT1), 0);
        // ENABLE1 mirrors the same arithmetic.
        write_u32(&mut g, ENABLE1_W1TS, 0x0000_0030);
        assert_eq!(read_u32(&g, ENABLE1), 0x30);
        write_u32(&mut g, ENABLE1_W1TC, 0x0000_0010);
        assert_eq!(read_u32(&g, ENABLE1), 0x20);
        assert_eq!(read_u32(&g, ENABLE1_W1TC), 0x20, "W1TC reads ENABLE1");
    }

    #[test]
    fn status_w1ts_w1tc_arithmetic() {
        let mut g = Esp32s3Gpio::new();
        write_u32(&mut g, STATUS_W1TS, 0x8000_0001);
        assert_eq!(read_u32(&g, STATUS), 0x8000_0001);
        write_u32(&mut g, STATUS_W1TC, 0x8000_0000);
        assert_eq!(read_u32(&g, STATUS), 0x0000_0001);
        write_u32(&mut g, STATUS1_W1TS, 0xFFFF_FFFF);
        assert_eq!(read_u32(&g, STATUS1), BANK1_MASK);
        write_u32(&mut g, STATUS1_W1TC, BANK1_MASK);
        assert_eq!(read_u32(&g, STATUS1), 0);
    }

    #[test]
    fn in_write_stores_into_input_cell_per_svd_access() {
        let mut g = Esp32s3Gpio::new();
        // SVD marks IN.DATA_NEXT read-write: writes land in the same cell
        // set_pin_input drives, so read-back stays coherent.
        write_u32(&mut g, IN, 0x0000_00F0);
        assert_eq!(read_u32(&g, IN), 0x0000_00F0);
        g.set_pin_input(0, true);
        assert_eq!(read_u32(&g, IN), 0x0000_00F1);
        // IN1 stores under the 22-bit second-bank mask.
        write_u32(&mut g, IN1, 0xFFFF_FFFF);
        assert_eq!(read_u32(&g, IN1), BANK1_MASK);
    }

    #[test]
    fn read_only_registers_ignore_writes() {
        let mut g = Esp32s3Gpio::new();
        // STRAP keeps its silicon-captured value.
        write_u32(&mut g, STRAP, 0xFFFF_FFFF);
        assert_eq!(read_u32(&g, STRAP), 0x0000_0008);
        // Interrupt-status mirrors are RO and stay 0.
        for off in [
            0x5C,
            0x60,
            0x64,
            0x68,
            0x6C,
            0x70,
            STATUS_NEXT,
            STATUS_NEXT1,
        ] {
            write_u32(&mut g, off, 0xFFFF_FFFF);
            assert_eq!(read_u32(&g, off), 0, "RO reg at {off:#x}");
        }
    }

    // ── RMT Stage 1: output pad edges reach the observer ─────────────────

    /// Firmware-path proof: drive an output pad high→low→high the way firmware
    /// would (byte writes to OUT_W1TS / OUT_W1TC, exactly the bus write path),
    /// ticking the peripheral between edges, and assert the observer captured
    /// the EXACT edge sequence WITH correct per-edge timing (sim_cycle stamps).
    #[test]
    fn output_register_edges_reach_observer_with_timing() {
        let mut g = Esp32s3Gpio::new();
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());

        // cycle 0: nothing. Advance to cycle 10, then rising edge on pin 4.
        for _ in 0..10 {
            g.tick();
        }
        write_u32(&mut g, OUT_W1TS, 1 << 4); // pin 4: 0->1 @ cycle 10

        // Advance to cycle 25, falling edge.
        for _ in 0..15 {
            g.tick();
        }
        write_u32(&mut g, OUT_W1TC, 1 << 4); // pin 4: 1->0 @ cycle 25

        // Advance to cycle 40, rising again.
        for _ in 0..15 {
            g.tick();
        }
        write_u32(&mut g, OUT_W1TS, 1 << 4); // pin 4: 0->1 @ cycle 40

        let events = obs.events.lock().unwrap();
        assert_eq!(
            *events,
            vec![
                (4, false, true, 10),
                (4, true, false, 25),
                (4, false, true, 40)
            ],
            "exact pin-4 edge sequence with timing; got {events:?}"
        );
    }

    /// Peripheral-path proof (RMT Stage 1 seam): a `drive_pad_output` caller —
    /// standing in for a future timed RMT playback engine bit-banging a WS2812
    /// line — flips pad 6 through a short bit pattern, and the SAME observer
    /// mechanism captures the exact edge sequence with timing.
    #[test]
    fn drive_pad_output_edges_reach_observer_with_timing() {
        let mut g = Esp32s3Gpio::new();
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());

        // A 3-bit "waveform" on pin 6 at cycles 5, 8, 12.
        for _ in 0..5 {
            g.tick();
        }
        assert!(g.drive_pad_output(6, true)); // 0->1 @ 5
        for _ in 0..3 {
            g.tick();
        }
        assert!(g.drive_pad_output(6, false)); // 1->0 @ 8
        for _ in 0..4 {
            g.tick();
        }
        assert!(g.drive_pad_output(6, true)); // 0->1 @ 12

        // Pad state is observable back through the output accessor.
        assert_eq!(g.read_gpio_output(6), Some(true));

        let events = obs.events.lock().unwrap();
        assert_eq!(
            *events,
            vec![
                (6, false, true, 5),
                (6, true, false, 8),
                (6, false, true, 12)
            ],
            "exact pin-6 edge sequence with timing; got {events:?}"
        );
    }

    /// The peripheral seam must not double-fire on a redundant level: driving a
    /// pad to the level it already holds is a no-op (WS2812 encoders emit long
    /// same-level runs — those must not spam observers).
    #[test]
    fn drive_pad_output_same_level_does_not_fire() {
        let mut g = Esp32s3Gpio::new();
        g.drive_pad_output(3, true);
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());
        assert!(g.drive_pad_output(3, true)); // already high
        assert!(
            obs.events.lock().unwrap().is_empty(),
            "no observer event for an unchanged pad level"
        );
    }

    /// Out-of-range pins (> 48) are rejected without touching state/observers;
    /// pin 48 (onboard NeoPixel) is accepted.
    #[test]
    fn drive_pad_output_rejects_pins_above_48() {
        let mut g = Esp32s3Gpio::new();
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());
        assert!(!g.drive_pad_output(49, true));
        assert!(!g.drive_pad_output(200, false));
        assert!(g.drive_pad_output(48, true), "pin 48 is a valid bank-1 pad");
        // Only the pin-48 edge should be recorded.
        let events = obs.events.lock().unwrap();
        assert_eq!(*events, vec![(48, false, true, 0)]);
    }

    /// Bank-1 (GPIO32..53) proof: a GPIO48 edge reaches the observer both via an
    /// OUT1 register write AND via `drive_pad_output`, with correct timing —
    /// this is the onboard-NeoPixel pin on most S3 boards.
    #[test]
    fn bank1_gpio48_edges_reach_observer_with_timing() {
        // Route A: OUT1 register writes (bit 16 = pin 48).
        let mut g = Esp32s3Gpio::new();
        let obs = Arc::new(TestObserver::default());
        g.add_observer(obs.clone());
        for _ in 0..7 {
            g.tick();
        }
        write_u32(&mut g, OUT1_W1TS, 1 << 16); // pin 48: 0->1 @ cycle 7
        for _ in 0..5 {
            g.tick();
        }
        write_u32(&mut g, OUT1_W1TC, 1 << 16); // pin 48: 1->0 @ cycle 12
        assert_eq!(read_u32(&g, OUT1), 0, "OUT1 reads back the bank-1 latch");
        assert_eq!(
            *obs.events.lock().unwrap(),
            vec![(48, false, true, 7), (48, true, false, 12)],
            "OUT1 register write must fire GPIO48 observer edges with timing"
        );

        // Route B: peripheral drive via drive_pad_output.
        let mut g2 = Esp32s3Gpio::new();
        let obs2 = Arc::new(TestObserver::default());
        g2.add_observer(obs2.clone());
        for _ in 0..3 {
            g2.tick();
        }
        assert!(g2.drive_pad_output(48, true)); // 0->1 @ 3
        for _ in 0..9 {
            g2.tick();
        }
        assert!(g2.drive_pad_output(48, false)); // 1->0 @ 12
        assert_eq!(read_u32(&g2, OUT1), 0);
        assert_eq!(
            *obs2.events.lock().unwrap(),
            vec![(48, false, true, 3), (48, true, false, 12)],
            "drive_pad_output must fire GPIO48 observer edges with timing"
        );
    }

    // ── Task 2: GPIO-matrix output routing (FUNCn_OUT_SEL) ───────────────

    /// The output-matrix lookup resolves which pad(s) a peripheral output signal
    /// drives: route GPIO48 (and a fan-out pad) to RMT channel 0 and assert the
    /// lookup finds them. This is what a Stage-2 RMT channel calls to learn its
    /// pad instead of trusting board config.
    #[test]
    fn func_out_sel_routes_rmt_signal_to_pad() {
        let mut g = Esp32s3Gpio::new();
        // Reset: no pad routes an RMT signal (all sit at SIG_GPIO_OUT).
        assert!(g.pads_for_output_signal(RMT_SIG_OUT0).is_empty());
        // Route GPIO48 (onboard NeoPixel) to RMT channel 0's output signal.
        write_u32(&mut g, FUNC0_OUT_SEL_CFG + 48 * 4, RMT_SIG_OUT0);
        assert_eq!(g.pads_for_output_signal(RMT_SIG_OUT0), vec![48]);
        // A signal can fan out to multiple pads; results are pad-ascending.
        write_u32(&mut g, FUNC0_OUT_SEL_CFG + 5 * 4, RMT_SIG_OUT0);
        assert_eq!(g.pads_for_output_signal(RMT_SIG_OUT0), vec![5, 48]);
        // Other RMT channels stay unrouted.
        assert!(g.pads_for_output_signal(RMT_SIG_OUT1).is_empty());
    }

    /// `gpio_routing` now reads the output matrix: a routed RMT pad reports
    /// `Af` + the signal name, an enabled-but-unrouted pad reports plain
    /// `Output`, and a disabled pad reports `Input` — across both banks.
    #[test]
    fn gpio_routing_reports_rmt_af_and_plain_gpio() {
        use crate::peripherals::gpio::GpioMode;
        let mut g = Esp32s3Gpio::new();
        // Enable GPIO48 output (ENABLE1 bit 16) and route it to RMT_SIG_OUT2.
        write_u32(&mut g, ENABLE1_W1TS, 1 << 16);
        write_u32(&mut g, FUNC0_OUT_SEL_CFG + 48 * 4, RMT_SIG_OUT2);
        let r48 = g.gpio_routing(48).unwrap();
        assert_eq!(r48.mode, GpioMode::Af);
        assert_eq!(r48.func.as_deref(), Some("RMT_SIG_OUT2"));
        // Enable GPIO5 output, leave the reset selector → plain GPIO output.
        write_u32(&mut g, ENABLE_W1TS, 1 << 5);
        let r5 = g.gpio_routing(5).unwrap();
        assert_eq!(r5.mode, GpioMode::Output);
        assert!(r5.func.is_none(), "unrouted enabled pad is plain GPIO");
        // Disabled pad → Input; out-of-range → None.
        assert_eq!(g.gpio_routing(6).unwrap().mode, GpioMode::Input);
        assert!(g.gpio_routing(54).is_none());
    }

    // ── IO_MUX pull-up (Arduino INPUT_PULLUP) ─────────────────────────────
    //
    // Mirrors the ESP32-C3's `input_pullup_*` tests. Measured defect before
    // this landed: on an S3, `pinMode(p, INPUT_PULLUP); digitalRead(p)`
    // returned 0 with nothing wired to the pin (real silicon reads 1), so
    // every button-to-GND lab read permanently pressed.

    /// Absolute addresses on the S3 memory map, so the test exercises the same
    /// MMIO path firmware does.
    const GPIO_BASE: u64 = 0x6000_4000;
    const IO_MUX_BASE: u64 = 0x6000_9000;
    /// `IO_MUX_GPIOn_REG` = base + 0x04 + n*4 (SVD `GPIO%s`, dim 49).
    fn io_mux_gpio(pin: u64) -> u64 {
        IO_MUX_BASE + 0x04 + pin * 4
    }
    /// Arduino-core pad words: `FUN_DRV=2 | FUN_IE | MCU_SEL=GPIO`, with and
    /// without `FUN_WPU` (bit 8).
    const PAD_INPUT: u32 = 0x0000_1A00;
    const PAD_INPUT_PULLUP: u32 = 0x0000_1B00;

    /// Build the S3 the way the firmware-execution path does — the coded
    /// `configure_xtensa_esp32s3`, which is where the IO_MUX is registered.
    fn s3_bus() -> crate::bus::SystemBus {
        let mut bus = crate::bus::SystemBus::new();
        crate::system::xtensa::configure_xtensa_esp32s3(
            &mut bus,
            &crate::system::xtensa::Esp32s3Opts::default(),
        );
        bus
    }

    fn with_gpio<R>(bus: &mut crate::bus::SystemBus, f: impl FnOnce(&mut Esp32s3Gpio) -> R) -> R {
        let idx = bus
            .find_peripheral_index_by_name("gpio")
            .expect("S3 GPIO is present");
        let gpio = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<Esp32s3Gpio>())
            .expect("S3 GPIO model");
        f(gpio)
    }

    /// The headline behaviour: a pad with `FUN_WPU` set and nothing driving it
    /// reads 1; an external drive (a button to GND) still wins.
    #[test]
    fn esp32s3_input_pullup_releases_a_floating_pin_but_external_drive_wins() {
        use crate::Bus;
        let mut bus = s3_bus();

        // Cold reset already sets FUN_WPU (SVD GPIO%s reset = 0x0000_0B00).
        assert_eq!(bus.read_u32(io_mux_gpio(5)).unwrap(), 0x0000_0B00);
        with_gpio(&mut bus, |gpio| {
            assert_eq!(
                gpio.read_gpio_input(5),
                Some(true),
                "the cold IO_MUX FUN_WPU bit releases a floating GPIO5"
            );
            assert_eq!(gpio.read_gpio_pad(5), Some(true));
        });

        // pinMode(5, INPUT) clears FUN_WPU → the pad no longer reads high.
        bus.write_u32(io_mux_gpio(5), PAD_INPUT)
            .expect("emulate Arduino pinMode(GPIO5, INPUT)");
        with_gpio(&mut bus, |gpio| {
            assert_eq!(gpio.read_gpio_input(5), Some(false), "INPUT clears FUN_WPU");
            assert_eq!(gpio.read_gpio_pad(5), Some(false));
        });

        // pinMode(5, INPUT_PULLUP) sets it again → released pin reads 1.
        bus.write_u32(io_mux_gpio(5), PAD_INPUT_PULLUP)
            .expect("emulate Arduino pinMode(GPIO5, INPUT_PULLUP)");
        with_gpio(&mut bus, |gpio| {
            assert_eq!(
                gpio.read_gpio_input(5),
                Some(true),
                "pull-up releases GPIO5 high"
            );
            assert_eq!(gpio.read_gpio_pad(5), Some(true));
        });

        // A button pulling the pin to GND is an external drive and beats the
        // weak pull-up; releasing it drives high again.
        with_gpio(&mut bus, |gpio| {
            assert!(gpio.set_gpio_input(5, false));
            assert_eq!(
                gpio.read_gpio_input(5),
                Some(false),
                "an external drive beats the weak internal pull-up"
            );
            assert!(gpio.set_gpio_input(5, true));
            assert_eq!(gpio.read_gpio_input(5), Some(true));
        });
    }

    /// What `digitalRead` actually executes: a load from `GPIO_IN`. This is the
    /// register the measured sketch read as 0.
    #[test]
    fn esp32s3_input_pullup_is_visible_in_the_gpio_in_register() {
        use crate::Bus;
        let mut bus = s3_bus();

        // GPIO6 unconnected + INPUT_PULLUP, GPIO7 unconnected + INPUT.
        bus.write_u32(io_mux_gpio(6), PAD_INPUT_PULLUP).unwrap();
        bus.write_u32(io_mux_gpio(7), PAD_INPUT).unwrap();

        let in_word = bus.read_u32(GPIO_BASE + IN).unwrap();
        assert_ne!(
            in_word & (1 << 6),
            0,
            "NOWIRE-PU6 must read 1: FUN_WPU with nothing driving the pad"
        );
        assert_eq!(
            in_word & (1 << 7),
            0,
            "FLOAT7 has no pull-up and nothing driving it"
        );

        // A button on GPIO5 to GND, held closed, with INPUT_PULLUP.
        bus.write_u32(io_mux_gpio(5), PAD_INPUT_PULLUP).unwrap();
        with_gpio(&mut bus, |gpio| assert!(gpio.set_gpio_input(5, false)));
        assert_eq!(
            bus.read_u32(GPIO_BASE + IN).unwrap() & (1 << 5),
            0,
            "a closed button to GND still reads 0 through GPIO_IN"
        );
    }

    /// Bank 1 (`GPIO_IN1`, pads 32..48) goes through the same rule. Pads 49..53
    /// have no `IO_MUX_GPIOn_REG` on the S3 and therefore never float high.
    #[test]
    fn esp32s3_input_pullup_reaches_bank_one_through_in1() {
        use crate::Bus;
        let mut bus = s3_bus();

        let in1 = bus.read_u32(GPIO_BASE + IN1).unwrap();
        assert_ne!(in1 & (1 << (47 - 32)), 0, "GPIO47 floats high at reset");
        assert_ne!(in1 & (1 << (48 - 32)), 0, "GPIO48 floats high at reset");
        assert_eq!(
            in1 & !0x0001_FFFF,
            0,
            "GPIO49..53 have no IO_MUX pad word, so no pull-up"
        );

        bus.write_u32(io_mux_gpio(47), PAD_INPUT).unwrap();
        let in1 = bus.read_u32(GPIO_BASE + IN1).unwrap();
        assert_eq!(in1 & (1 << (47 - 32)), 0, "INPUT clears GPIO47's FUN_WPU");
        assert_ne!(in1 & (1 << (48 - 32)), 0, "GPIO48 is untouched");
    }

    /// Direction-aware: an enabled output driver shows the value it drives, not
    /// the pad's weak pull-up.
    #[test]
    fn esp32s3_enabled_output_driver_beats_the_pad_pullup() {
        use crate::Bus;
        let mut bus = s3_bus();
        bus.write_u32(io_mux_gpio(8), PAD_INPUT_PULLUP).unwrap();
        with_gpio(&mut bus, |gpio| {
            assert_eq!(gpio.read_gpio_pad(8), Some(true), "released, pulled up");
        });

        // pinMode(8, OUTPUT); digitalWrite(8, LOW).
        bus.write_u32(GPIO_BASE + ENABLE_W1TS, 1 << 8).unwrap();
        bus.write_u32(GPIO_BASE + OUT_W1TC, 1 << 8).unwrap();
        with_gpio(&mut bus, |gpio| {
            assert_eq!(
                gpio.read_gpio_pad(8),
                Some(false),
                "an enabled output driver shows the driven value"
            );
        });
        bus.write_u32(GPIO_BASE + OUT_W1TS, 1 << 8).unwrap();
        with_gpio(&mut bus, |gpio| {
            assert_eq!(gpio.read_gpio_pad(8), Some(true))
        });
    }

    /// No IO_MUX on the bus → no pull-ups, exactly as before this change. This
    /// is the guard that the new term cannot invent a high level on a port that
    /// was never wired to a pad-control bank.
    #[test]
    fn esp32s3_gpio_without_io_mux_wiring_reads_undriven_pads_low() {
        let mut g = Esp32s3Gpio::new();
        assert_eq!(g.read_gpio_input(5), Some(false));
        assert_eq!(g.read_gpio_pad(5), Some(false));
        assert_eq!(read_u32(&g, IN), 0);
        assert_eq!(read_u32(&g, IN1), 0);
        g.set_pin_input(5, true);
        assert_eq!(g.read_gpio_input(5), Some(true));
    }

    /// A `FUN_WPU` write after an external drive was asserted must NOT undo the
    /// drive — the released level only applies to pads nothing is driving.
    #[test]
    fn esp32s3_pullup_write_does_not_override_a_standing_external_drive() {
        use crate::Bus;
        let mut bus = s3_bus();
        bus.write_u32(io_mux_gpio(9), PAD_INPUT).unwrap();
        with_gpio(&mut bus, |gpio| {
            assert!(gpio.set_gpio_input(9, false));
            assert_eq!(gpio.read_gpio_input(9), Some(false));
        });
        bus.write_u32(io_mux_gpio(9), PAD_INPUT_PULLUP).unwrap();
        with_gpio(&mut bus, |gpio| {
            assert_eq!(
                gpio.read_gpio_input(9),
                Some(false),
                "the wire still holds GPIO9 low"
            );
        });
    }

    #[test]
    fn unmapped_offsets_read_zero_and_ignore_writes() {
        let mut g = Esp32s3Gpio::new();
        // The 0x630..0x6F8 hole and offsets at/above 0x700 must NOT
        // round-trip — the coverage probe's baseline depends on it.
        for off in [0x630u64, 0x680, 0x6F8, 0x700, 0x7FC] {
            write_u32(&mut g, off, 0xDEAD_BEEF);
            assert_eq!(read_u32(&g, off), 0, "hole at {off:#x}");
        }
    }

    /// A pad's own drive is its output stage only: the external level is not
    /// a drive (to a probe it is), and an open-drain 1 releases the pad so it
    /// reads the wire.
    #[test]
    fn the_own_drive_is_the_output_stage_and_open_drain_releases() {
        use crate::logic_capture::PadDrive;
        use crate::pins::own_drive;
        let mut g = Esp32s3Gpio::new();
        g.set_gpio_input(7, true);
        assert_eq!(g.read_gpio_pad_drive(7), Some(PadDrive::Driven), "probe");
        assert_eq!(own_drive(&g, 7), Some(PadDrive::HighZ), "own");
        assert_eq!(
            g.set_external(49, External::Level(true)),
            None,
            "GPIO49 has no pad"
        );
        write_u32(&mut g, PIN0 + 7 * 4, 1 << 2); // PAD_DRIVER
        write_u32(&mut g, OUT_W1TS, 1 << 7);
        write_u32(&mut g, ENABLE_W1TS, 1 << 7);
        assert_eq!(own_drive(&g, 7), Some(PadDrive::HighZ), "released");
        g.set_gpio_input(7, false);
        assert_eq!(g.read_gpio_pad(7), Some(false), "reads the wire");
        write_u32(&mut g, OUT_W1TC, 1 << 7);
        assert_eq!(own_drive(&g, 7), Some(PadDrive::Driven));
        // Routed to a matrix signal with no published wire: unknown.
        write_u32(&mut g, FUNC0_OUT_SEL_CFG + 7 * 4, 71);
        assert_eq!(own_drive(&g, 7), None);
    }

    /// An external edge latches GPIO_STATUS per INT_TYPE, shows in
    /// GPIO_PCPU_INT with INT_ENA bit 13, asserts matrix source 16 and arms
    /// one scheduler event per change; `STATUS_W1TC` drops it. A push tap
    /// sees the external edge too (it used to bypass the tap).
    #[test]
    fn an_external_edge_raises_matrix_source_16_and_reaches_the_tap() {
        use crate::logic_capture::LogicTap;
        let mut g = Esp32s3Gpio::new();
        assert!(g.uses_scheduler());
        let tap = LogicTap::new();
        assert!(g.install_watch(crate::pins::PadWatch::probes(&tap, &[(3, 0)])));
        tap.set_armed(true);
        write_u32(&mut g, PIN0 + 3 * 4, (2 << 7) | (1 << 13)); // falling
        g.set_gpio_input(3, true);
        assert_eq!(read_u32(&g, STATUS), 0, "rising is not selected");
        g.set_gpio_input(3, false);
        assert_eq!(read_u32(&g, STATUS), 1 << 3);
        assert_eq!(read_u32(&g, PCPU_INT), 1 << 3);
        assert_eq!(g.matrix_irq_sources(), vec![16]);
        assert_eq!(g.take_scheduled_events().len(), 1);
        assert!(g.take_scheduled_events().is_empty());
        write_u32(&mut g, STATUS_W1TC, 1 << 3);
        assert!(g.matrix_irq_sources().is_empty());
        assert_eq!(g.take_scheduled_events().len(), 1);
        assert!(tap.take_events().len() >= 2, "both external edges pushed");
    }

    /// `pinMode(p, OUTPUT)` leaves `FUN_IE` set, so `digitalRead(p)` reads the
    /// level the pad itself drives, on both banks. With `FUN_IE` clear the
    /// input buffer is off and the released level shows instead.
    #[test]
    fn esp32s3_driven_output_pad_reads_back_through_gpio_in_when_fun_ie_is_set() {
        use crate::Bus;
        let mut bus = s3_bus();
        let in_ = GPIO_BASE + IN;
        let in1 = GPIO_BASE + IN1;

        bus.write_u32(io_mux_gpio(4), 0x0000_1A02).unwrap(); // IE, no WPU
        bus.write_u32(GPIO_BASE + ENABLE_W1TS, 1 << 4).unwrap();
        assert_eq!(bus.read_u32(in_).unwrap() & (1 << 4), 0, "driving low");
        bus.write_u32(GPIO_BASE + OUT_W1TS, 1 << 4).unwrap();
        assert_ne!(bus.read_u32(in_).unwrap() & (1 << 4), 0, "driving high");
        with_gpio(&mut bus, |g| assert_eq!(g.read_gpio_input(4), Some(true)));
        bus.write_u32(GPIO_BASE + OUT_W1TC, 1 << 4).unwrap();
        assert_eq!(bus.read_u32(in_).unwrap() & (1 << 4), 0);

        // Bank 1: GPIO33 is bit 1 of IN1 / OUT1 / ENABLE1.
        bus.write_u32(io_mux_gpio(33), 0x0000_1A02).unwrap();
        bus.write_u32(GPIO_BASE + ENABLE1_W1TS, 1 << 1).unwrap();
        bus.write_u32(GPIO_BASE + OUT1_W1TS, 1 << 1).unwrap();
        assert_ne!(bus.read_u32(in1).unwrap() & (1 << 1), 0);
        bus.write_u32(GPIO_BASE + OUT1_W1TC, 1 << 1).unwrap();
        assert_eq!(bus.read_u32(in1).unwrap() & (1 << 1), 0);

        // FUN_IE clear: the driven level is not sampled.
        bus.write_u32(io_mux_gpio(5), 0x0000_1802).unwrap();
        bus.write_u32(GPIO_BASE + ENABLE_W1TS, 1 << 5).unwrap();
        bus.write_u32(GPIO_BASE + OUT_W1TS, 1 << 5).unwrap();
        assert_eq!(bus.read_u32(in_).unwrap() & (1 << 5), 0);
    }
    /// ESP32-S3 TRM, GPIO Matrix "GPIO Interrupt": with the input buffer on
    /// (`FUN_IE`), the interrupt logic samples the pad itself, so the pad's
    /// own output edge latches `GPIO_STATUS` when `PINn.INT_TYPE` selects it.
    #[test]
    fn own_output_edge_latches_status_when_fun_ie_is_set() {
        use crate::Bus;
        let mut bus = s3_bus();
        bus.write_u32(io_mux_gpio(4), 0x0000_1A02).unwrap(); // FUN_IE
        bus.write_u32(GPIO_BASE + PIN0 + 4 * 4, (1 << 7) | (1 << 13))
            .unwrap(); // rising, INT_ENA
        bus.write_u32(GPIO_BASE + ENABLE_W1TS, 1 << 4).unwrap();
        with_gpio(&mut bus, |g| {
            assert_eq!(g.reg(STATUS), 0);
            assert!(!g.irq_line());
        });
        bus.write_u32(GPIO_BASE + OUT_W1TS, 1 << 4).unwrap();
        with_gpio(&mut bus, |g| {
            assert_eq!(g.reg(STATUS), 1 << 4, "rising output edge latched");
            assert!(g.irq_line());
            assert_eq!(g.matrix_irq_sources(), vec![16]);
        });
    }

    #[test]
    fn own_output_edge_does_not_latch_when_fun_ie_is_clear() {
        use crate::Bus;
        let mut bus = s3_bus();
        bus.write_u32(io_mux_gpio(5), 0x0000_1802).unwrap(); // no FUN_IE
        bus.write_u32(GPIO_BASE + PIN0 + 5 * 4, (1 << 7) | (1 << 13))
            .unwrap();
        bus.write_u32(GPIO_BASE + ENABLE_W1TS, 1 << 5).unwrap();
        bus.write_u32(GPIO_BASE + OUT_W1TS, 1 << 5).unwrap();
        with_gpio(&mut bus, |g| {
            assert_eq!(g.reg(STATUS), 0);
            assert!(!g.irq_line());
        });
    }

    /// A matrix-routed peripheral driving the pad (`drive_pad_output`) is the
    /// same own-output edge.
    #[test]
    fn peripheral_driven_output_edge_latches_status_when_fun_ie_is_set() {
        use crate::Bus;
        let mut bus = s3_bus();
        bus.write_u32(io_mux_gpio(6), 0x0000_1A02).unwrap();
        bus.write_u32(GPIO_BASE + PIN0 + 6 * 4, (1 << 7) | (1 << 13))
            .unwrap();
        bus.write_u32(GPIO_BASE + ENABLE_W1TS, 1 << 6).unwrap();
        with_gpio(&mut bus, |g| {
            assert!(g.drive_pad_output(6, true));
            assert_eq!(g.reg(STATUS), 1 << 6);
            assert!(g.irq_line());
        });
    }

    /// GPIO32..48 join the pin interface: an outside level lands in `IN1`
    /// at bit `pin - 32`, `OUT1` / `ENABLE1` drive the pad (open drain
    /// releasing a 1), and an INT_TYPE on `PIN40` latches `STATUS1` and
    /// raises source 16 through `PCPU_INT1`. GPIO49..53 have no pad.
    #[test]
    fn bank_one_pads_take_input_drive_output_and_interrupt() {
        use crate::pins::Out;
        let mut g = Esp32s3Gpio::new();
        assert_eq!(g.pin_count(), 49);
        assert_eq!(g.set_external(49, External::Level(true)), None);
        assert_eq!(g.driver(49), None);
        // Rising edge on GPIO40, to the PRO CPU (INT_ENA bit 13).
        write_u32(&mut g, PIN0 + 4 * 40, (1 << 7) | (1 << 13));
        let change = g.set_external(40, External::Level(true)).unwrap();
        assert_eq!((change.before, change.after), (false, true));
        assert_eq!(read_u32(&g, IN1), 1 << 8);
        assert_eq!(read_u32(&g, IN), 0, "bank 0 untouched");
        assert_eq!(g.external(40), External::Level(true));
        assert_eq!(g.read_gpio_input(40), Some(true));
        assert_eq!(g.read_gpio_pad(40), Some(true));
        assert_eq!(read_u32(&g, STATUS1), 1 << 8);
        assert_eq!(read_u32(&g, STATUS), 0);
        assert_eq!(read_u32(&g, PCPU_INT1), 1 << 8);
        assert_eq!(g.matrix_irq_sources(), vec![16]);
        assert_eq!(g.take_scheduled_events().len(), 1);
        write_u32(&mut g, STATUS1_W1TC, 1 << 8);
        assert!(g.matrix_irq_sources().is_empty());
        // Arming an edge type on a pad already high latches nothing.
        g.set_external(44, External::Level(true));
        write_u32(&mut g, PIN0 + 4 * 44, 1 << 7);
        assert_eq!(read_u32(&g, STATUS1), 0, "no edge before it was armed");
        // GPIO41 push-pull out: OUT1 / ENABLE1 bit 9, not GPIO9.
        write_u32(&mut g, OUT1_W1TS, 1 << 9);
        write_u32(&mut g, ENABLE1_W1TS, 1 << 9);
        assert_eq!(g.driver(41).unwrap().out, Out::High);
        assert_eq!(g.driver(9).unwrap().out, Out::Off, "GPIO9 is not GPIO41");
        assert_eq!(g.read_gpio_output(41), Some(true));
        // Open drain: the 1 is released and the pad reads the wire.
        write_u32(&mut g, PIN0 + 4 * 41, 1 << 2);
        assert_eq!(g.driver(41).unwrap().out, Out::Off);
        g.set_external(41, External::Level(false));
        assert_eq!(read_u32(&g, IN1) & (1 << 9), 0);
        write_u32(&mut g, OUT1_W1TC, 1 << 9);
        assert_eq!(g.driver(41).unwrap().out, Out::Low);
    }

    /// A peripheral driving a bank-1 pad (`drive_pad_output`, the RMT seam)
    /// latches `GPIO_STATUS1` like a register write does.
    #[test]
    fn peripheral_driven_bank_one_edge_latches_status1() {
        let mut g = Esp32s3Gpio::new();
        write_u32(&mut g, ENABLE1_W1TS, 1 << 15);
        assert!(g.drive_pad_output(47, true), "not armed yet: no latch");
        assert_eq!(read_u32(&g, STATUS1), 0);
        write_u32(&mut g, PIN0 + 4 * 47, 2 << 7); // falling edge
        assert!(g.drive_pad_output(47, false));
        assert_eq!(read_u32(&g, STATUS1), 1 << 15);
        assert_eq!(read_u32(&g, STATUS), 0);
    }

    /// GP-SPI3 on bank-1 pads: `SPI3_Q` (67) routed in from GPIO37 takes
    /// the net's level; `SPI3_CLK` (66) routed out on GPIO36 becomes a net
    /// line once GPIO36 joins a net. FUNC36 is indexed by the pad, ENABLE1
    /// by bit 4: GPIO4 has nothing to do with it.
    #[test]
    fn a_bank_one_pad_routed_to_spi3_carries_the_line_both_ways() {
        use crate::peripherals::esp_gpspi_wire::{LINE_MISO, LINE_SCK, SPI_NET_LINES};
        use crate::peripherals::pad_lines::{LineDrive, PadLines};
        let wire = Arc::new(PadLines::new(SPI_NET_LINES, &[false, false, true, false]));
        wire.set_mode(LINE_MISO, LineDrive::Input);
        let mut g = Esp32s3Gpio::new();
        g.bind_spi_lines(&wire, SPI3_SIGNALS);
        write_u32(&mut g, FUNC0_OUT_SEL_CFG + 4 * 36, 66);
        write_u32(&mut g, ENABLE1_W1TS, 1 << 4);
        assert_eq!(
            g.gpio_routing(36).unwrap().func.as_deref(),
            Some("SPI3_CLK")
        );
        g.join_wire(4);
        assert!(!wire.on_net(LINE_SCK), "GPIO4 is not GPIO36");
        g.join_wire(36);
        assert!(wire.on_net(LINE_SCK));
        g.join_wire(37);
        g.set_external(37, External::Level(true));
        assert!(g.take_wire_input_edges().is_empty(), "not routed in yet");
        write_u32(&mut g, FUNC0_IN_SEL_CFG + 4 * 67, (1 << 7) | 37);
        assert!(wire.on_net(LINE_MISO));
        let edges = g.take_wire_input_edges();
        assert_eq!(edges.len(), 1);
        assert_eq!((edges[0].line, edges[0].level), (LINE_MISO, true));
        g.set_external(37, External::Level(false));
        let edges = g.take_wire_input_edges();
        assert_eq!((edges[0].line, edges[0].level), (LINE_MISO, false));
        // SCK drives the pad as the line does.
        wire.drive_line(LINE_SCK, LineDrive::PushPull, true);
        assert_eq!(g.driver(36).unwrap().out, crate::pins::Out::High);
        assert_eq!(g.read_gpio_pad(36), Some(true));
    }
}
