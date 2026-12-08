// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP32-classic SPI controller (SPI0/SPI1 flash + HSPI/VSPI).
//!
//! Models the register window used by:
//!   * Arduino / bare-metal MOSI streams to displays (SPI2/SPI3), and
//!   * SPI flash command traffic on SPI0/SPI1 (JEDEC RDID, RDSR, WREN, …)
//!     that `esp_flash_init_main` / `bootloader_read_flash_id` issue.
//!
//! Reference: ESP32 TRM v4.6 §7 (SPI Controller), register layout Table 7-3
//! and `soc/esp32/register/soc/spi_reg.h`. Offsets match classic ESP32
//! (NOT ESP32-S3, whose USER block sits 4 bytes higher and whose W buffer
//! starts at 0x58).
//!
//! Register window is 0x100 bytes wide. Modeled fields:
//!   * SPI_CMD_REG (0x00) — USR (bit 18) + dedicated FLASH_* bits;
//!     all trigger bits auto-clear on completion.
//!   * SPI_ADDR_REG (0x04) — flash byte address for USR address phase.
//!   * SPI_RD_STATUS_REG (0x10) — result of dedicated FLASH_RDID / FLASH_RDSR.
//!   * SPI_USER_REG (0x1C) — USR_MOSI / USR_MISO / USR_COMMAND bits.
//!   * SPI_USER2_REG (0x24) — command opcode (bits[15:0]) + bitlen.
//!   * SPI_MOSI_DLEN_REG (0x28) — bit length minus 1; sizes MOSI stream.
//!   * SPI_MISO_DLEN_REG (0x2C) — bit length minus 1; sizes MISO fill.
//!   * SPI_W0..W15 (0x80..0xBC) — 64-byte FIFO; little-endian byte order.
//!   * USR flash writes (WREN/WRDI, page program 0x02, erase 0x20/0x52/0xD8/0xC7)
//!     land in the shared flash backing — the path ESP-IDF 5 NVS uses on SPI1.
//!   * Other offsets — round-tripped (firmware RMW / polls).
//!
//! On `CMD_REG` write with bit 18 (USR) set, the peripheral synchronously:
//!   1. If USR_MOSI: streams MOSI bytes from the FIFO to attached devices.
//!   2. If USR_MISO: fills the FIFO from the modeled flash-command response
//!      (JEDEC id, status, optional READ of flash backing).
//!   3. Clears CMD so firmware's busy-poll (`CMD == 0`) exits.
//!
//! Dedicated FLASH_* command bits (RDID/RDSR/WREN/…) complete the same way
//! and deposit results in `SPI_RD_STATUS` where the ROM/driver expects them.
//!
//! GPIO chip select follows the STM32 route (`bus/spi_cs.rs`): a device whose
//! `cs_pin` is a plain GPIO output driven high is off the bus, and CS edges
//! reach it as `cs_select` / `cs_release`. A `cs_pin` that is not a plain
//! GPIO output (hardware CS through the GPIO matrix, or a pad not configured
//! yet) keeps the device on the bus, as before this route.

use crate::cycle_clock::CycleClock;
use crate::peripherals::esp_gpspi_wire::EspSpiWire;
use crate::peripherals::pad_lines::PadLines;
use crate::peripherals::spi::SpiDevice;
use crate::peripherals::spi_waveform::SpiFraming;
use crate::{Bus, Peripheral, PeripheralTickResult, SimResult};
use std::sync::{Arc, Mutex};

/// Read once per process — this sits on the SPI transfer path.
fn spi_debug_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LABWIRED_SPI_DEBUG").is_ok())
}

/// Classic-ESP32 core clock. The GP-SPI divisors count APB (80 MHz) ticks and
/// the engine's cycle axis is CPU cycles, so a bit period is scaled by
/// `CPU_CLOCK_HZ / APB_CLK_HZ` — exact here, 240 being a whole multiple of 80.
const CPU_CLOCK_HZ: u64 = 240_000_000;

const REG_CMD: u64 = 0x00;
const REG_ADDR: u64 = 0x04;
/// Classic SPI_RD_STATUS_REG — dedicated FLASH_RDID / FLASH_RDSR land here.
const REG_RD_STATUS: u64 = 0x10;
pub const REG_USER: u64 = 0x1C;
const REG_USER2: u64 = 0x24;
const REG_MOSI_DLEN: u64 = 0x28;
const REG_MISO_DLEN: u64 = 0x2C;
const FIFO_START: u64 = 0x80;
const FIFO_END: u64 = 0xC0; // exclusive — W0..W15 = 64 bytes

/// `SPI_CLOCK_REG` — classic `spi_reg.h` :328. **0x18**, not the C3/S3's 0x0C.
const REG_CLOCK: u64 = 0x18;
/// `SPI_PIN_REG` — classic `spi_reg.h` :587. Classic has NO `SPI_MISC`; the
/// clock-idle polarity that the C3/S3 keep in `MISC` (0x20) lives here.
const REG_PIN: u64 = 0x34;

/// `SPI_CLK_EQU_SYSCLK` (CLOCK bit 31) — `spi_reg.h` :332.
const CLK_EQU_SYSCLK: u32 = 1 << 31;
/// `SPI_CLKDIV_PRE` (CLOCK [30:18], **13 bits**) — `spi_reg.h` :341, `_V 0x1FFF`.
/// ⚠️ The C3/S3 field is only four bits wide; masking with the sibling's 0xF
/// would silently clamp every divider above 15 and report a rate the firmware
/// never asked for.
const CLKDIV_PRE_SHIFT: u32 = 18;
const CLKDIV_PRE_MASK: u32 = 0x1FFF;
/// `SPI_CLKCNT_N` (CLOCK [17:12], 6 bits) — `spi_reg.h` :348.
const CLKCNT_N_SHIFT: u32 = 12;
const CLKCNT_N_MASK: u32 = 0x3F;
/// `SPI_CK_OUT_EDGE` (CPHA) — `SPI_USER` bit **7** on classic (`spi_reg.h`
/// :506). ⚠️ The C3 and the S3 put it at bit 9; reading the sibling's bit gives
/// a trace at the right rate framed on the wrong phase, which decodes to
/// something plausible and wrong.
const CK_OUT_EDGE: u32 = 1 << 7;
/// `SPI_CK_IDLE_EDGE` (CPOL) — `SPI_PIN` bit 29 (`spi_reg.h` :599).
const CK_IDLE_EDGE: u32 = 1 << 29;

/// Engine cycles in one SCK period, from this controller's own `SPI_CLOCK`.
///
/// `f_spi = f_apb / ((CLKDIV_PRE + 1) * (CLKCNT_N + 1))`, or `f_apb` outright
/// when `CLK_EQU_SYSCLK` is set — which is the register's RESET state
/// (`spi_reg.h` :329 records `default: 1'b1`). `None` below two cycles per bit,
/// where [`crate::peripherals::wave_plan::WavePlan`] cannot keep a period's
/// halves distinct and nothing honest can be drawn.
///
/// Deliberately NOT `esp_gpspi_wire::bit_time_cycles`: that reads the same three
/// field POSITIONS out of a register at a different offset with a different
/// `CLKDIV_PRE` width. Only the narration machinery is shared, never the decode.
fn bit_time_cycles(clock_reg: u32) -> Option<u64> {
    let apb_ticks = if clock_reg & CLK_EQU_SYSCLK != 0 {
        1
    } else {
        let pre = u64::from((clock_reg >> CLKDIV_PRE_SHIFT) & CLKDIV_PRE_MASK) + 1;
        let n = u64::from((clock_reg >> CLKCNT_N_SHIFT) & CLKCNT_N_MASK) + 1;
        pre * n
    };
    let ticks = apb_ticks * CPU_CLOCK_HZ / crate::peripherals::esp_gpspi_wire::APB_CLK_HZ;
    (ticks >= 2).then_some(ticks)
}

/// How `SPI_PIN` and `SPI_USER` currently frame a byte on the wire.
///
/// Width is fixed at 8: `SPI_MOSI_DLEN` counts the transaction in BITS and the
/// transaction engine walks the W buffer a byte at a time, so a byte is the unit
/// that reaches the wire. `SPI_WR_BIT_ORDER` (`SPI_CTRL` bit 26, `spi_reg.h`
/// :142) selects LSB-first and is NOT read here — the narrator only draws
/// MSB-first, which is what every ESP-IDF/Arduino path programs; a firmware that
/// flipped it would get a trace at the right rate with the bits reversed, so it
/// is called out rather than silently assumed.
fn framing(pin_reg: u32, user_reg: u32) -> SpiFraming {
    SpiFraming {
        cpol: pin_reg & CK_IDLE_EDGE != 0,
        cpha: user_reg & CK_OUT_EDGE != 0,
        bits: 8,
    }
}

const CMD_USR_BIT: u32 = 1 << 18;

// ── The registers the bit-level net engine reads, classic layout ─────────
//
// `esp_gpspi_net` speaks the C3/C6/S3 GP-SPI register file. The classic SPI is
// the older IP: the same fields at other offsets and bits (classic
// `soc/esp32/include/soc/spi_reg.h`, TRM v4.6 §7.7), so this model answers the
// engine through a translated view ([`NetView`]) rather than the engine
// learning a second layout.

/// `SPI_CTRL_REG` — `WR_BIT_ORDER` (26) / `RD_BIT_ORDER` (25), the C3's bits.
const REG_CTRL: u64 = 0x08;
/// `SPI_CTRL2_REG` — `SETUP_TIME` [3:0], `HOLD_TIME` [7:4] (SPI clock cycles
/// of CS setup / hold, the C3's `USER1.CS_SETUP_TIME` / `CS_HOLD_TIME`).
const REG_CTRL2: u64 = 0x14;
/// `SPI_USER1_REG` — `ADDR_BITLEN` [31:26], `DUMMY_CYCLELEN` [7:0].
const REG_USER1: u64 = 0x20;
/// `SPI_SLAVE_REG` — `TRANS_DONE` (4), `SLAVE_MODE` (30).
const REG_SLAVE: u64 = 0x38;
/// `SPI_SLV_RD_BIT_REG` — `SLV_RDATA_BIT` [23:0]: bits a slave received
/// (esp-idf `spi_ll_slave_get_rcv_bitlen`).
const REG_SLV_RD_BIT: u64 = 0x64;
/// `SPI_USER` bits whose C3 positions differ: `CS_HOLD` 4 (C3 6), `CS_SETUP`
/// 5 (C3 7), `CK_I_EDGE` 6 (no C3 twin), `CK_OUT_EDGE` 7 (C3 9).
const USER_CS_HOLD: u32 = 1 << 4;
const USER_CS_SETUP: u32 = 1 << 5;
const USER_CK_I_EDGE: u32 = 1 << 6;
/// `SPI_SLAVE.TRANS_DONE`: the classic part's transaction-done flag, for
/// master and slave alike (it has no `SPI_DMA_INT_RAW.TRANS_DONE`).
const SLAVE_TRANS_DONE: u32 = 1 << 4;
const SLAVE_MODE: u32 = 1 << 30;
/// Scheduler token whose firing re-derives levels after a net transaction.
const NET_IRQ_TOKEN: u32 = u32::MAX - 1;
/// All CMD bits that launch an operation and auto-clear (bits [31:16]:
/// FLASH_READ..FLASH_PER plus USR). Firmware busy-polls until CMD == 0.
const CMD_TRIGGER_MASK: u32 = 0xFFFF_0000;

// Dedicated SPI_CMD_REG flash-command bits (classic ESP32 / SPI1).
const FLASH_RES: u32 = 1 << 20;
const FLASH_BE: u32 = 1 << 23;
const FLASH_SE: u32 = 1 << 24;
const FLASH_PP: u32 = 1 << 25;
const FLASH_WRSR: u32 = 1 << 26;
const FLASH_RDSR: u32 = 1 << 27;
const FLASH_RDID: u32 = 1 << 28;
const FLASH_WRDI: u32 = 1 << 29;
const FLASH_WREN: u32 = 1 << 30;
const FLASH_READ: u32 = 1 << 31;

pub const USER_USR_MOSI_BIT: u32 = 1 << 27;
const USER_USR_MISO_BIT: u32 = 1 << 28;
const USER_USR_COMMAND_BIT: u32 = 1 << 31;

// SPI NOR opcodes used by esp_flash / bootloader flash paths.
const CMD_READ: u8 = 0x03;
const CMD_FAST_READ: u8 = 0x0B;
const CMD_DREAD: u8 = 0x3B;
const CMD_QREAD: u8 = 0x6B;
const CMD_DIO_READ: u8 = 0xBB;
const CMD_QIO_READ: u8 = 0xEB;
const CMD_RDSR: u8 = 0x05;
const CMD_RDSR2: u8 = 0x35;
const CMD_RDSR3: u8 = 0x15;
const CMD_WRSR: u8 = 0x01;
const CMD_WRSR2: u8 = 0x31;
const CMD_WRSR3: u8 = 0x11;
const CMD_WREN: u8 = 0x06;
const CMD_WRDI: u8 = 0x04;
const CMD_SFDP: u8 = 0x5A;
const CMD_RDUID: u8 = 0x4B;
const CMD_RDID: u8 = 0x9F;
const CMD_PAGE_PROGRAM: u8 = 0x02;
const CMD_SECTOR_ERASE: u8 = 0x20; // 4 KiB
const CMD_BLOCK_ERASE_32K: u8 = 0x52;
const CMD_BLOCK_ERASE_64K: u8 = 0xD8;
const CMD_CHIP_ERASE: u8 = 0xC7;

// Flash status-register bits (SPI NOR standard).
const STATUS_WIP: u16 = 1 << 0;
const STATUS_WEL: u16 = 1 << 1;
const EXTERNAL_CAN_POLL_EVENT: u32 = u32::MAX;

/// JEDEC id returned for RDID: Winbond W25Q32-class (mfg 0xEF, type 0x40,
/// capacity 0x16 = 4 MiB). Matches the post-BROM `g_rom_flashchip` seed and
/// the bytes `memspi_host_read_id_hs` expects on the MISO wire (little-endian
/// in W0: 0xEF, 0x40, 0x16 → word 0x0016_40EF).
const JEDEC_ID: u32 = 0x0016_40EF;

#[derive(Default)]
pub struct Esp32Spi {
    cmd: u32,
    addr: u32,
    rd_status: u32,
    user: u32,
    user2: u32,
    mosi_dlen: u32,
    miso_dlen: u32,
    fifo: [u32; 16],
    /// Round-trip every other offset so firmware RMW sequences observe their writes.
    other: crate::FastMap<u64, u32>,

    /// Modeled flash status register 1 (WIP/WEL). Instant-complete model:
    /// WIP never stays set; WEL tracks WREN/WRDI.
    flash_status: u16,
    sr2: u8,
    sr3: u8,
    /// Optional flash array for USR READ/FAST_READ (and dedicated FLASH_READ).
    /// When absent, READ returns 0xFF bytes (erased flash).
    flash: Option<Arc<Mutex<Vec<u8>>>>,

    pub attached_devices: Vec<Box<dyn SpiDevice>>,
    /// Per-device GPIO chip-select state, index-aligned with
    /// `attached_devices`: `Some(true)` = CS pad driven low, `Some(false)` =
    /// driven high (off the bus), `None` = not a plain GPIO output, so the
    /// device stays on the bus.
    gpio_cs: Vec<Option<bool>>,

    /// Optional capture of every byte streamed via CMD.USR. Off by default;
    /// enable with `record_bytes()` so tests can inspect the wire trace
    /// without reaching into the attached device.
    record_enabled: bool,
    captured_bytes: Vec<u8>,
    transactions: u64,

    /// Levels published to matrix-routed pads, so a probe on `VSPICLK` /
    /// `VSPID` / `VSPICS0` measures the shifted bytes rather than the GPIO
    /// output latch. Inert until `SystemBus::wire_esp32_spi_pads` binds it;
    /// the narration machinery is shared with the C3/S3 (see
    /// [`crate::peripherals::esp_gpspi_wire`]) — only the register decode above
    /// is classic-specific.
    wire: EspSpiWire,
    /// Bus-published cycle clock. `Some` once the bus has attached it, which
    /// every production `add_peripheral`/`push_peripheral` does; `None` on a
    /// hand-built bus, where there is no axis to place a waveform on.
    clock: Option<CycleClock>,
    external_can_poll_scheduled: bool,
    /// The bit-level engine that runs instead of the transaction path while a
    /// line is on a world `gpio_net` ([`crate::peripherals::esp_gpspi_net`]).
    net: crate::peripherals::esp_gpspi_net::GpSpiNet,
    /// `SPI_SLAVE.TRANS_DONE` level last reported through a scheduler event.
    net_irq: crate::peripherals::esp_gpio_net::IrqLevelWatch,
}

impl std::fmt::Debug for Esp32Spi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Esp32Spi(cmd=0x{:08x} user=0x{:08x} mosi_dlen={} attached={})",
            self.cmd,
            self.user,
            self.mosi_dlen,
            self.attached_devices.len()
        )
    }
}

impl Esp32Spi {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a shared flash backing so USR READ/FAST_READ (and dedicated
    /// FLASH_READ) return real bytes. SPI0/SPI1 flash controllers can share
    /// the same backing the XIP windows use.
    pub fn set_flash_backing(&mut self, flash: Arc<Mutex<Vec<u8>>>) {
        self.flash = Some(flash);
    }

    /// The shared pad-line cell for SCK/MOSI/CS, created on first use.
    ///
    /// ⚠️ Creating the cell is what turns narration ON.
    /// `SystemBus::wire_esp32_spi_pads` resolves the GPIO port FIRST for that
    /// reason: a controller that owns a cell no route reaches still buffers
    /// every launched transaction, arms a wakeup per burst, and narrates into a
    /// wire nothing reads.
    pub(crate) fn pad_lines_arc(&mut self) -> Arc<PadLines> {
        let cpol = framing(self.read_word(REG_PIN), self.user).cpol;
        // With a MISO line: this controller can be a master or a slave on a
        // world `gpio_net` (`esp_gpspi_net`).
        self.wire.pad_lines_arc_with_miso(cpol)
    }

    /// `true` while the GPIO matrix routes one of this controller's lines to
    /// a pad on a world `gpio_net`: the bit engine owns the wire.
    fn net_mode(&self) -> bool {
        self.wire.wire_lines().is_some_and(PadLines::any_on_net)
    }

    fn net_now(&self) -> u64 {
        self.clock.as_ref().map_or(0, CycleClock::now)
    }

    /// Run `f` with the net engine, this model's translated register view as
    /// its host, and the wire, stamping the wire's reports with `now`.
    fn with_net<R>(
        &mut self,
        now: u64,
        f: impl FnOnce(
            &mut crate::peripherals::esp_gpspi_net::GpSpiNet,
            &mut NetView<'_>,
            &PadLines,
        ) -> R,
    ) -> Option<R> {
        let pads = self.wire.lines_arc()?;
        let mut net = std::mem::take(&mut self.net);
        pads.set_stamp(Some(now));
        let r = f(&mut net, &mut NetView(self), &pads);
        pads.set_stamp(None);
        self.net = net;
        Some(r)
    }

    /// Master transactions this controller has completed on a net.
    pub fn net_master_transactions(&self) -> u64 {
        self.net.master_transactions()
    }

    /// Slave transactions this controller has completed on a net.
    pub fn net_slave_transactions(&self) -> u64 {
        self.net.slave_transactions()
    }

    /// On a net, re-state every line's drive after a register write.
    fn net_apply_drive(&mut self) {
        if self.net_mode() {
            let now = self.net_now();
            self.with_net(now, |net, host, pads| net.apply_drive(host, pads));
        }
    }

    /// `SPI_SLAVE.TRANS_DONE` is up.
    fn trans_done(&self) -> bool {
        self.read_word(REG_SLAVE) & SLAVE_TRANS_DONE != 0
    }

    /// Publish a held burst once the wire has carried it. Without a cycle clock
    /// (a hand-built test bus) there is nowhere to place a waveform, so nothing
    /// is drawn.
    fn wire_flush(&mut self, force: bool) {
        let Some(now) = self.clock.as_ref().map(|c| c.now()) else {
            return;
        };
        self.wire.flush(now, force);
    }

    /// Raw device push — does NOT wrap for tracing. The only production caller
    /// is the bus choke point [`crate::bus::SystemBus::attach_spi_device`],
    /// which wraps first.
    pub(crate) fn push_device(&mut self, device: Box<dyn SpiDevice>) {
        self.attached_devices.push(device);
    }

    /// Enable wire-byte capture. Every byte streamed via CMD.USR after this
    /// call is appended to an internal buffer; `cap` caps memory by dropping
    /// older bytes once the buffer reaches that length.
    pub fn enable_byte_capture(&mut self, cap: usize) {
        self.record_enabled = true;
        self.captured_bytes.reserve(cap);
    }

    pub fn captured_bytes(&self) -> &[u8] {
        &self.captured_bytes
    }

    pub fn transactions(&self) -> u64 {
        self.transactions
    }

    fn read_word(&self, off: u64) -> u32 {
        match off {
            REG_CMD => self.cmd,
            REG_ADDR => self.addr,
            REG_RD_STATUS => self.rd_status,
            REG_USER => self.user,
            REG_USER2 => self.user2,
            REG_MOSI_DLEN => self.mosi_dlen,
            REG_MISO_DLEN => self.miso_dlen,
            off if (FIFO_START..FIFO_END).contains(&off) => {
                self.fifo[((off - FIFO_START) / 4) as usize]
            }
            other => self.other.get(&other).copied().unwrap_or(0),
        }
    }

    fn write_word(&mut self, off: u64, value: u32) {
        match off {
            // On a net the bit engine runs a user transaction on the wire (a
            // master), or the slave waits for the master's clock with USR
            // set; USR clears when the transaction is done.
            REG_CMD if value & CMD_USR_BIT != 0 && self.net_mode() => {
                self.cmd = CMD_USR_BIT;
                self.transactions += 1;
                let now = self.net_now();
                self.with_net(now, |net, host, pads| net.launch(host, now, pads));
            }
            REG_CMD => {
                self.cmd = value;
                if value & CMD_TRIGGER_MASK != 0 {
                    self.launch_command();
                } else {
                    // Lower CMD bits are reserved; never leave a sticky non-zero
                    // value that would hang `while (SPI_CMD_REG != 0)` polls.
                    self.cmd = 0;
                }
            }
            REG_ADDR => self.addr = value,
            REG_RD_STATUS => self.rd_status = value,
            REG_USER => self.user = value,
            REG_USER2 => self.user2 = value,
            REG_MOSI_DLEN => self.mosi_dlen = value,
            REG_MISO_DLEN => self.miso_dlen = value,
            off if (FIFO_START..FIFO_END).contains(&off) => {
                self.fifo[((off - FIFO_START) / 4) as usize] = value;
            }
            other => {
                self.other.insert(other, value);
            }
        }
    }

    /// Launch USR or a dedicated FLASH_* command; always auto-clear trigger bits.
    fn launch_command(&mut self) {
        let cmd = self.cmd;
        if cmd & CMD_USR_BIT != 0 {
            self.kick_user_transaction();
            return;
        }
        // Dedicated flash command bits (SPI1 flash controller / ROM helpers).
        if cmd & FLASH_WREN != 0 {
            self.flash_status |= STATUS_WEL;
        }
        if cmd & FLASH_WRDI != 0 {
            self.flash_status &= !STATUS_WEL;
        }
        // Dedicated commands take a right-justified 24-bit byte address in
        // ADDR[23:0]; PP and READ carry their byte count in ADDR[31:24]. That
        // is how ESP-IDF's `spi_flash_hal_program_page` and the ROM pack it
        // (`(addr & 0xFFFFFF) | (len << 24)`, then `CMD.FLASH_PP`), unlike the
        // left-justified USR address phase.
        let addr = (self.addr & 0x00FF_FFFF) as usize;
        let addr_len = (self.addr >> 24) as usize;
        if cmd & FLASH_PP != 0 {
            // Page program: W0.. holds the payload.
            let nbytes = if addr_len != 0 {
                addr_len
            } else {
                ((((self.mosi_dlen & 0x7FF) + 1) / 8) as usize).max(1)
            };
            self.program_flash(addr, nbytes);
            self.flash_status &= !(STATUS_WEL | STATUS_WIP);
        }
        if cmd & FLASH_SE != 0 {
            self.erase_flash(addr & !0xFFF, 4 * 1024);
            self.flash_status &= !(STATUS_WEL | STATUS_WIP);
        }
        if cmd & FLASH_BE != 0 {
            self.erase_flash(addr & !0xFFFF, 64 * 1024);
            self.flash_status &= !(STATUS_WEL | STATUS_WIP);
        }
        if cmd & FLASH_WRSR != 0 {
            self.flash_status &= !(STATUS_WEL | STATUS_WIP);
        }
        if cmd & FLASH_RDSR != 0 {
            self.rd_status = self.flash_status as u32;
        }
        if cmd & FLASH_RDID != 0 {
            // TRM: device id is read out to SPI_RD_STATUS.
            self.rd_status = JEDEC_ID;
        }
        if cmd & FLASH_READ != 0 {
            // Dedicated FLASH_READ deposits data in W0..; address in ADDR.
            let nbytes = if addr_len != 0 {
                addr_len
            } else {
                (((self.miso_dlen & 0x7FF) + 1) / 8) as usize
            };
            self.fill_fifo_from_flash(addr, nbytes.max(1));
        }
        if cmd & FLASH_RES != 0 {
            // Resume-from-powerdown: no data the boot path consumes.
        }
        if spi_debug_enabled() {
            eprintln!(
                "esp32_spi: dedicated cmd=0x{cmd:08x} status=0x{:04x} rd_status=0x{:08x}",
                self.flash_status, self.rd_status
            );
        }
        self.cmd = 0;
    }

    /// Run one user-defined transaction synchronously.
    ///
    /// With attached kit devices (VSPI/SPI3 sensors, panels): full-duplex
    /// exchange — each FIFO MOSI byte is clocked through every `SpiDevice`
    /// and the first non-zero MISO response is written back into the same
    /// FIFO lane when `USR_MISO` is set. CS is **not** pulsed per CMD.USR —
    /// real firmware holds CS via GPIO across many transfers. A device whose
    /// GPIO CS is driven high is skipped (see `sync_gpio_chip_selects`).
    ///
    /// Without attached devices: MISO still fills from the modeled SPI-NOR
    /// response for the opcode in USER2 (RDID/RDSR/READ/…). That path is what
    /// SPI0/SPI1 flash init uses.
    fn kick_user_transaction(&mut self) {
        self.transactions += 1;

        let mosi_en = self.user & USER_USR_MOSI_BIT != 0;
        let miso_en = self.user & USER_USR_MISO_BIT != 0;
        let has_slaves = !self.attached_devices.is_empty();

        if has_slaves && (mosi_en || miso_en) {
            // Prefer the MOSI length when both are programmed (Arduino SPI.transfer
            // sets them equal); pure-MISO kits still work via miso_dlen alone.
            let bits = if mosi_en {
                (self.mosi_dlen & 0x7FF) + 1
            } else {
                (self.miso_dlen & 0x7FF) + 1
            };
            let byte_count = (bits.div_ceil(8) as usize).min(self.fifo.len() * 4);
            let framing = framing(self.read_word(REG_PIN), self.user);
            let bit_time = bit_time_cycles(self.read_word(REG_CLOCK));
            let now = self.clock.as_ref().map_or(0, |c| c.now());
            for i in 0..byte_count {
                let wi = i / 4;
                let shift = (i % 4) * 8;
                let mosi = if mosi_en {
                    ((self.fifo[wi] >> shift) & 0xFF) as u8
                } else {
                    0
                };
                if self.record_enabled {
                    self.captured_bytes.push(mosi);
                }
                self.wire.push(mosi, framing, bit_time, now);
                let mut miso = 0u8;
                for (index, dev) in self.attached_devices.iter_mut().enumerate() {
                    let selected = self.gpio_cs.get(index).copied().flatten() != Some(false);
                    if !selected && !dev.clocks_when_deselected() {
                        continue;
                    }
                    let resp = dev.transfer(mosi);
                    if selected && miso == 0 {
                        miso = resp;
                    }
                }
                if miso_en {
                    self.fifo[wi] =
                        (self.fifo[wi] & !(0xFFu32 << shift)) | ((miso as u32) << shift);
                }
            }
        } else {
            // No kit slaves: MOSI still narrates the wire for pad capture;
            // MISO comes from the flash-array user opcode path (SPI0/SPI1).
            if mosi_en {
                let bits = (self.mosi_dlen & 0x7FF) + 1;
                let byte_count = bits.div_ceil(8) as usize;
                let framing = framing(self.read_word(REG_PIN), self.user);
                let bit_time = bit_time_cycles(self.read_word(REG_CLOCK));
                let now = self.clock.as_ref().map_or(0, |c| c.now());
                for i in 0..byte_count {
                    let word = self.fifo[i / 4];
                    let byte = ((word >> ((i % 4) * 8)) & 0xFF) as u8;
                    if self.record_enabled {
                        self.captured_bytes.push(byte);
                    }
                    self.wire.push(byte, framing, bit_time, now);
                }
            }
            if miso_en {
                self.execute_flash_user_miso();
            } else if self.user & USER_USR_COMMAND_BIT != 0 {
                self.execute_flash_user_write();
            }
        }

        // Clear every command-launch bit so poll-until-CMD==0 exits.
        self.cmd = 0;
    }

    /// Fill W0.. from the flash opcode in USER2 (bits[15:0]).
    fn execute_flash_user_miso(&mut self) {
        let opcode = (self.user2 & 0xFFFF) as u8;
        let read_bytes = (((self.miso_dlen & 0x7FF) + 1) / 8) as usize;
        let addr = (self.addr >> 8) as usize;

        if spi_debug_enabled() {
            eprintln!(
                "esp32_spi: USR miso op=0x{opcode:02x} addr=0x{addr:06x} bytes={read_bytes} user2=0x{:08x}",
                self.user2
            );
        }

        match opcode {
            CMD_RDID => {
                // Wire order mfg, type, capacity → LE word 0x001640EF.
                self.fifo[0] = JEDEC_ID;
            }
            CMD_RDSR => self.fifo[0] = self.flash_status as u32,
            CMD_RDSR2 => self.fifo[0] = self.sr2 as u32,
            CMD_RDSR3 => self.fifo[0] = self.sr3 as u32,
            CMD_WREN => self.flash_status |= STATUS_WEL,
            CMD_WRDI => self.flash_status &= !STATUS_WEL,
            CMD_WRSR => {
                self.sr2 = ((self.fifo[0] >> 8) & 0xFF) as u8;
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_WRSR2 => {
                self.sr2 = (self.fifo[0] & 0xFF) as u8;
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_WRSR3 => {
                self.sr3 = (self.fifo[0] & 0xFF) as u8;
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_RDUID => {
                // Non-trivial unique id (esp_flash rejects all-0 / all-1).
                self.fifo[0] = 0x1716_1514;
                self.fifo[1] = 0x1F1E_1D1C;
            }
            CMD_SFDP => {
                // No SFDP table → zeros so driver falls back to RDID size.
                let n = read_bytes.max(1).div_ceil(4).min(self.fifo.len());
                for w in self.fifo.iter_mut().take(n) {
                    *w = 0;
                }
            }
            // Data-read family (single/dual/quad). Without these, DIO/QIO host
            // modes leave W0.. at 0 and NVS marks blank pages CORRUPT.
            CMD_READ | CMD_FAST_READ | CMD_DREAD | CMD_QREAD | CMD_DIO_READ | CMD_QIO_READ => {
                self.fill_fifo_from_flash(addr, read_bytes.max(1));
            }
            _ => {
                // Unknown opcode with MISO: leave FIFO unchanged (usually 0).
            }
        }
    }

    /// Run a USR flash command that has a command phase and no read-back:
    /// the write-enable latch, page program (payload in W0.., length from
    /// `MOSI_DLEN`) and the erase family. ESP-IDF 5's `esp_flash` issues
    /// every NVS / `Preferences` write and erase this way on SPI1; without it
    /// the driver reads `WIP` clear, reports success, and the data never
    /// reaches the array. Like a real SPI NOR part, program and erase need
    /// `WEL` (set by WREN) and clear it when they finish.
    fn execute_flash_user_write(&mut self) {
        let opcode = (self.user2 & 0xFFFF) as u8;
        let addr = (self.addr >> 8) as usize;
        let wel = self.flash_status & STATUS_WEL != 0;
        if spi_debug_enabled() {
            eprintln!(
                "esp32_spi: USR write op=0x{opcode:02x} addr=0x{addr:06x} wel={wel} mosi_bits={}",
                (self.mosi_dlen & 0x7FF) + 1
            );
        }
        match opcode {
            CMD_WREN => self.flash_status |= STATUS_WEL,
            CMD_WRDI => self.flash_status &= !STATUS_WEL,
            CMD_PAGE_PROGRAM if wel => {
                let nbytes = if self.user & USER_USR_MOSI_BIT != 0 {
                    ((self.mosi_dlen & 0x7FF) + 1).div_ceil(8) as usize
                } else {
                    0
                };
                self.program_flash(addr, nbytes);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_SECTOR_ERASE if wel => {
                self.erase_flash(addr & !0xFFF, 4 * 1024);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_BLOCK_ERASE_32K if wel => {
                self.erase_flash(addr & !0x7FFF, 32 * 1024);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_BLOCK_ERASE_64K if wel => {
                self.erase_flash(addr & !0xFFFF, 64 * 1024);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_CHIP_ERASE if wel => {
                self.erase_flash(0, usize::MAX);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            _ => {}
        }
    }

    fn fill_fifo_from_flash(&mut self, addr: usize, nbytes: usize) {
        let nbytes = nbytes.min(64);
        let mut buf = vec![0xFFu8; nbytes];
        if let Some(flash) = &self.flash {
            if let Ok(f) = flash.lock() {
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = f.get(addr + i).copied().unwrap_or(0xFF);
                }
            }
        }
        for (w, chunk) in buf.chunks(4).enumerate() {
            if w >= self.fifo.len() {
                break;
            }
            let mut word = 0u32;
            for (j, &b) in chunk.iter().enumerate() {
                word |= (b as u32) << (8 * j);
            }
            self.fifo[w] = word;
        }
    }

    /// SPI NOR page program: FIFO bytes AND into flash (only 1→0 without erase).
    fn program_flash(&mut self, addr: usize, nbytes: usize) {
        let Some(flash) = &self.flash else {
            return;
        };
        let Ok(mut f) = flash.lock() else {
            return;
        };
        let nbytes = nbytes.min(256).min(64); // hardware FIFO is 64B
        for i in 0..nbytes {
            let word = self.fifo[i / 4];
            let byte = ((word >> ((i % 4) * 8)) & 0xFF) as u8;
            let at = addr + i;
            if at < f.len() {
                f[at] &= byte;
            }
        }
    }

    /// SPI NOR erase: set region to 0xFF. `len == usize::MAX` → whole array.
    fn erase_flash(&mut self, addr: usize, len: usize) {
        let Some(flash) = &self.flash else {
            return;
        };
        let Ok(mut f) = flash.lock() else {
            return;
        };
        if len == usize::MAX {
            f.fill(0xFF);
            return;
        }
        let start = addr.min(f.len());
        let end = (addr.saturating_add(len)).min(f.len());
        if start < end {
            f[start..end].fill(0xFF);
        }
    }
}

/// The classic SPI register file as the C3-layout GP-SPI net engine reads it
/// (`esp_gpspi_net`'s offsets and bits). Every field the engine uses exists
/// on the classic part, at its own place:
///
/// | engine (C3) | classic |
/// |---|---|
/// | `CMD.USR` (24) | `SPI_CMD.USR` (18) |
/// | `ADDR`, `CTRL` bit order, `USER2` | same offsets and bits |
/// | `USER` `DOUTDIN` 0, `CS_HOLD` 6, `CS_SETUP` 7, `CK_OUT_EDGE` 9, phases 27..31 | `SPI_USER` 0, 4, 5, 7, 27..31 |
/// | `USER1` `ADDR_BITLEN` [31:27], `CS_SETUP_TIME` [21:17], `CS_HOLD_TIME` [26:22], dummy [7:0] | `SPI_USER1` [31:26] and [7:0], `SPI_CTRL2` `SETUP_TIME` [3:0] / `HOLD_TIME` [7:4] |
/// | `MS_DLEN` | `SPI_MOSI_DLEN` (`SPI_MISO_DLEN` for a read-only transaction) |
/// | `MISC` `CS0_DIS` 0, `CK_IDLE_EDGE` 29, `CS_KEEP_ACTIVE` 30 | `SPI_PIN` 0, 29, 30 |
/// | `W0..W15` at 0x98 | `SPI_W0..W15` at 0x80 |
/// | `SLAVE.MODE` (26) | `SPI_SLAVE.SLAVE_MODE` (30) |
/// | `SLAVE.CLK_MODE_13` (slave CPHA) | `!SPI_USER.CK_I_EDGE ^ CPOL` (esp-idf `spi_ll_slave_set_mode`: mode 0 sets `CK_I_EDGE`) |
/// | `SLAVE1.DATA_BITLEN` (bits received) | `SPI_SLV_RD_BIT.SLV_RDATA_BIT` |
/// | `SPI_DMA_INT_RAW.TRANS_DONE` | `SPI_SLAVE.TRANS_DONE` (4) |
struct NetView<'a>(&'a mut Esp32Spi);

impl NetView<'_> {
    fn classic_w(off: u64) -> Option<u64> {
        use crate::peripherals::esp_gpspi_net::REG_W0;
        (REG_W0..REG_W0 + 64)
            .contains(&off)
            .then(|| FIFO_START + (off - REG_W0))
    }
}

impl crate::peripherals::esp_gpspi_net::GpSpiHost for NetView<'_> {
    fn reg(&self, off: u64) -> u32 {
        use crate::peripherals::esp_gpspi_net as n;
        let s = &*self.0;
        let bit = |v: u32, from: u32, to: u32| ((v >> from) & 1) << to;
        match off {
            n::REG_CMD => bit(s.cmd, 18, 24),
            n::REG_ADDR => s.addr,
            n::REG_CTRL => s.read_word(REG_CTRL),
            n::REG_USER => {
                let u = s.user;
                let flag = |mask: u32, to: u32| if u & mask != 0 { 1 << to } else { 0 };
                (u & (1 | (0x1F << 27)))
                    | flag(USER_CS_HOLD, 6)
                    | flag(USER_CS_SETUP, 7)
                    | flag(CK_OUT_EDGE, 9)
            }
            n::REG_USER1 => {
                let u1 = s.read_word(REG_USER1);
                let c2 = s.read_word(REG_CTRL2);
                (((u1 >> 26) & 0x1F) << 27)
                    | (((c2 >> 4) & 0xF) << 22)
                    | ((c2 & 0xF) << 17)
                    | (u1 & 0xFF)
            }
            n::REG_USER2 => s.user2,
            n::REG_MS_DLEN => {
                if s.user & USER_USR_MOSI_BIT == 0 && s.user & USER_USR_MISO_BIT != 0 {
                    s.miso_dlen & 0xFF_FFFF
                } else {
                    s.mosi_dlen & 0xFF_FFFF
                }
            }
            n::REG_MISC => s.read_word(REG_PIN) & (1 | (1 << 29) | (1 << 30)),
            n::REG_SLAVE => {
                let slave = s.read_word(REG_SLAVE);
                let cpol = s.read_word(REG_PIN) & CK_IDLE_EDGE != 0;
                let cpha = (s.user & USER_CK_I_EDGE == 0) != cpol;
                (if slave & SLAVE_MODE != 0 { 1 << 26 } else { 0 }) | if cpha { 1 << 2 } else { 0 }
            }
            n::REG_SLAVE1 => s.read_word(REG_SLV_RD_BIT),
            off => Self::classic_w(off).map_or(0, |w| s.read_word(w)),
        }
    }

    fn set_reg(&mut self, off: u64, value: u32) {
        use crate::peripherals::esp_gpspi_net as n;
        match off {
            // The engine only ever clears USR when a transaction is done.
            n::REG_CMD => {
                if value & (1 << 24) == 0 {
                    self.0.cmd &= !CMD_USR_BIT;
                }
            }
            n::REG_SLAVE1 => self.0.write_word(REG_SLV_RD_BIT, value & 0xFF_FFFF),
            off => {
                if let Some(w) = Self::classic_w(off) {
                    self.0.write_word(w, value);
                }
            }
        }
    }

    fn raise(&mut self, bits: u32) {
        if bits & crate::peripherals::esp_gpspi_net::INT_TRANS_DONE != 0 {
            let slave = self.0.read_word(REG_SLAVE);
            self.0.write_word(REG_SLAVE, slave | SLAVE_TRANS_DONE);
        }
    }

    fn bit_time(&self) -> Option<u64> {
        bit_time_cycles(self.0.read_word(REG_CLOCK))
    }
}

impl Peripheral for Esp32Spi {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    fn line_names(&self) -> &'static [&'static str] {
        crate::peripherals::esp_gpspi_wire::SPI_NET_LINES
    }

    fn wire_lines(&self) -> Option<&PadLines> {
        self.wire.wire_lines()
    }

    fn wire_input_edge(&mut self, line: usize, level: bool, cycle: u64) -> bool {
        if !self.net_mode() {
            return false;
        }
        let changed = self
            .with_net(cycle, |net, host, pads| {
                net.on_edge(host, line, level, pads)
            })
            .unwrap_or(false);
        changed || self.net.deadline().is_some()
    }

    fn spi_attached_devices(&self) -> Option<&Vec<Box<dyn crate::peripherals::device::SpiDevice>>> {
        Some(&self.attached_devices)
    }

    fn spi_attached_devices_mut(
        &mut self,
    ) -> Option<&mut Vec<Box<dyn crate::peripherals::device::SpiDevice>>> {
        Some(&mut self.attached_devices)
    }

    fn gpio_chip_select_pins(&self) -> Vec<String> {
        self.attached_devices
            .iter()
            .map(|d| d.cs_pin().to_string())
            .filter(|pin| !pin.is_empty())
            .collect()
    }

    /// Re-read each device's CS pad and deliver the edges that moved, the
    /// same rule as the STM32 route: `cs_select` when it goes low,
    /// `cs_release` when it leaves low.
    fn sync_gpio_chip_selects(&mut self, bus: &dyn Bus) {
        // `take_spi_devices` can empty the device list behind our back.
        self.gpio_cs.resize(self.attached_devices.len(), None);
        for (index, device) in self.attached_devices.iter_mut().enumerate() {
            let pin = device.cs_pin();
            if pin.is_empty() {
                continue;
            }
            let next = bus.read_gpio_output_by_label(pin).map(|high| !high);
            let was = self.gpio_cs[index] == Some(true);
            let now = next == Some(true);
            if now && !was {
                device.cs_select();
            } else if was && !now {
                device.cs_release();
            }
            self.gpio_cs[index] = next;
        }
    }

    /// This controller hosts off-chip SPI devices, so the machine's central
    /// device-time drive fans elapsed µs out to them — the same drive, the same
    /// deltas and the same source the attached I²C slaves get. Phase A of the
    /// YAML device machine: a declarative device must not be able to tell which
    /// bus it hangs off by how much time it is told has passed.
    fn drives_central_device_time(&self) -> bool {
        true
    }

    fn has_attached_time_devices(&self) -> bool {
        !self.attached_devices.is_empty()
    }

    fn advance_attached_device_time_us(&mut self, us: u64) {
        if us == 0 {
            return;
        }
        for dev in &mut self.attached_devices {
            dev.advance_time_us(us);
        }
    }

    /// Tier 2: collect this controller's attached devices' pin drives.
    fn drain_attached_pin_drives(&mut self, out: &mut Vec<(String, String, bool)>) {
        for dev in &mut self.attached_devices {
            crate::peripherals::device::drain_spi_pin_drives(&mut **dev, out);
        }
    }

    /// This model needs the walk EXACTLY when it is not on the scheduler.
    ///
    /// ⚠️ It used to be a flat `false` under the note "inert walk: SPI
    /// transactions run atomically at the launching CMD write". That was true
    /// while `tick()` was literally `default()`. It stopped being true the
    /// moment `tick()` gained the burst flush: on a build without
    /// `event-scheduler` the walk is the ONLY thing that publishes a narration,
    /// so a flat `false` is the walk-starvation claim that
    /// `crates/core/src/tests/walk_starvation_contract.rs` exists to catch —
    /// and it caught this.
    ///
    /// The negation shape is what keeps `SystemBus::derive_walk_deletable`
    /// (which is ALL-OR-NOTHING across the bus) unchanged where it matters:
    /// under the feature a cycle clock is always attached, so
    /// [`Self::uses_scheduler`] is true, this is false, and the bus stays as
    /// deletable as it was — the [`Self::take_scheduled_events`] chain owns
    /// publication and arms one wakeup per burst. Without the feature the walk
    /// always runs regardless (`legacy_walk_disabled` is only read there) and
    /// [`Self::tick`] publishes.
    fn needs_legacy_walk(&self) -> bool {
        !self.uses_scheduler()
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let word_off = offset & !3;
        let byte_off = (offset & 3) * 8;
        let word = self.read_word(word_off);
        Ok(((word >> byte_off) & 0xFF) as u8)
    }

    /// Side-effect-free probe, so `inspect` shows this controller's real
    /// registers instead of reporting them unreadable.
    ///
    /// Delegation is safe here because `read_word` is a pure function of model
    /// state: this controller's only interior mutability is the `Arc<Mutex<_>>`
    /// flash backing image, which no register read consumes. Contrast
    /// `Esp32I2c`, where a REG_DATA read pops the RX FIFO and `peek` therefore
    /// has to decode without consuming. Check the read path before copying this
    /// into another peripheral.
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word_off = offset & !3;
        let byte_off = (offset & 3) * 8;
        // Read current word so partial byte writes preserve the rest.
        let mut word = self.read_word(word_off);
        word &= !(0xFFu32 << byte_off);
        word |= (value as u32) << byte_off;
        self.write_word(word_off, word);
        self.net_apply_drive();
        Ok(())
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        // Word-granular fast path — many ESP32 drivers issue STA on the FIFO
        // and SPI_CMD as full word writes. Avoiding the per-byte RMW means
        // CMD_USR isn't fired four times per word write.
        if offset & 3 == 0 {
            self.write_word(offset, value);
            self.net_apply_drive();
            Ok(())
        } else {
            // Misaligned — fall back to byte path.
            for i in 0..4 {
                self.write(offset + i, ((value >> (i * 8)) & 0xFF) as u8)?;
            }
            Ok(())
        }
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "layout": "esp32_spi",
            "cmd": self.cmd,
            "user": self.user,
            "mosi_dlen": self.mosi_dlen,
            "attached_devices": self.attached_devices.len(),
        })
    }

    /// Runtime snapshot — controller registers plus per-attached-device
    /// blobs. Device blobs are keyed by CS pin so the restorer can match
    /// them up regardless of attach order.
    fn runtime_snapshot(&self) -> Vec<u8> {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct Snap {
            cmd: u32,
            user: u32,
            mosi_dlen: u32,
            captured_bytes: Vec<u8>,
            transactions: u64,
            // (cs_pin, opaque device snapshot bytes)
            devices: Vec<(String, Vec<u8>)>,
        }
        let snap = Snap {
            cmd: self.cmd,
            user: self.user,
            mosi_dlen: self.mosi_dlen,
            captured_bytes: self.captured_bytes.clone(),
            transactions: self.transactions,
            devices: self
                .attached_devices
                .iter()
                .map(|d| (d.cs_pin().to_string(), d.runtime_snapshot()))
                .collect(),
        };
        bincode::serialize(&snap).expect("bincode serialize Esp32Spi")
    }

    fn restore_runtime_snapshot(&mut self, bytes: &[u8]) -> SimResult<()> {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct Snap {
            cmd: u32,
            user: u32,
            mosi_dlen: u32,
            captured_bytes: Vec<u8>,
            transactions: u64,
            devices: Vec<(String, Vec<u8>)>,
        }
        let snap: Snap = bincode::deserialize(bytes).map_err(|e| {
            crate::SimulationError::NotImplemented(format!("Esp32Spi snapshot decode: {e}"))
        })?;
        self.cmd = snap.cmd;
        self.user = snap.user;
        self.mosi_dlen = snap.mosi_dlen;
        self.captured_bytes = snap.captured_bytes;
        self.transactions = snap.transactions;
        for (cs_pin, blob) in snap.devices {
            if let Some(dev) = self
                .attached_devices
                .iter_mut()
                .find(|d| d.cs_pin() == cs_pin)
            {
                dev.restore_runtime_snapshot(&blob)?;
            }
        }
        Ok(())
    }

    /// Legacy-walk publication point. Under `event-scheduler` the walk skips
    /// this model (see [`Self::uses_scheduler`]) and the event chain owns it;
    /// without the feature this is where a held burst reaches the pads. Inert —
    /// one `is_empty` — on every bus that never routed an SPI pad, which is what
    /// this method did in full before the wire existed.
    fn tick(&mut self) -> PeripheralTickResult {
        self.wire_flush(false);
        if self.net.deadline().is_some_and(|d| d <= self.net_now()) {
            let now = self.net_now();
            self.with_net(now, |net, host, pads| net.step(host, now, pads));
        }
        for device in &mut self.attached_devices {
            device.poll_external_bus();
        }
        PeripheralTickResult::default()
    }

    /// Driven by the event scheduler once the bus has attached its cycle clock
    /// (production `add_peripheral`/`push_peripheral` always do, under the
    /// `event-scheduler` feature). The per-cycle walk then skips this
    /// peripheral; nothing here advances on its own, so there is no counter to
    /// sync and no interrupt level to re-export — only the burst flush, which
    /// [`Self::take_scheduled_events`] arms. Without a clock (feature off, or a
    /// hand-built bus) it stays on the legacy walk and `tick()` publishes.
    fn uses_scheduler(&self) -> bool {
        cfg!(feature = "event-scheduler") && self.clock.is_some()
    }

    /// Arm ONE wakeup for a held burst, at the cycle the wire finishes carrying
    /// it. Costs nothing unless a lab has BOTH routed a pad and launched a
    /// transaction, so a 64-byte burst is one wakeup rather than 100 000 walk
    /// ticks. Mirrors `Esp32c3Spi`.
    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        if self.clock.is_none() {
            return Vec::new();
        }
        let mut events = Vec::new();
        if self.net_mode() {
            let now = self.net_now();
            if let Some(ev) = self.net.take_event(now) {
                events.push(ev);
            }
            if self.net_irq.take(self.trans_done()).is_some() {
                events.push((0, NET_IRQ_TOKEN));
            }
        }
        if self.wire.is_pending() && !self.wire.scheduled {
            let now = self.clock.as_ref().map_or(0, |clock| clock.now());
            self.wire.arm_seq = self.wire.arm_seq.wrapping_add(1);
            if self.wire.arm_seq == EXTERNAL_CAN_POLL_EVENT {
                self.wire.arm_seq = 0;
            }
            self.wire.scheduled = true;
            events.push((self.wire.ready_in(now), self.wire.arm_seq));
        }
        let has_external_bus = self
            .attached_devices
            .iter()
            .any(|device| device.needs_external_bus_poll());
        if has_external_bus && !self.external_can_poll_scheduled {
            self.external_can_poll_scheduled = true;
            events.push((0, EXTERNAL_CAN_POLL_EVENT));
        }
        events
    }

    fn on_event(
        &mut self,
        event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        if event_token == crate::peripherals::esp_gpspi_net::NET_TOKEN {
            let now = _sched.now();
            let next = self
                .with_net(now, |net, host, pads| net.on_event(host, now, pads))
                .flatten();
            return crate::sched::EventResult {
                reschedule_delay: next,
                ..Default::default()
            };
        }
        if event_token == NET_IRQ_TOKEN {
            return crate::sched::EventResult::default();
        }
        if event_token == EXTERNAL_CAN_POLL_EVENT {
            for device in &mut self.attached_devices {
                device.poll_external_bus();
            }
            return crate::sched::EventResult {
                reschedule_delay: Some(1),
                ..Default::default()
            };
        }
        if event_token != self.wire.arm_seq {
            // Stale token from a superseded arm; the live chain owns publication.
            return crate::sched::EventResult::default();
        }
        self.wire_flush(false);
        // A flush that reported LevelsOnly keeps its bytes; `ready_in` is then 0,
        // so `max(1)` retries next cycle and converges as the run grows.
        let now = self.clock.as_ref().map_or(0, |c| c.now());
        let pending = self.wire.is_pending();
        self.wire.scheduled = pending;
        crate::sched::EventResult {
            reschedule_delay: pending.then(|| self.wire.ready_in(now).max(1)),
            ..Default::default()
        }
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn for_each_attached_sim_input(
        &mut self,
        f: &mut dyn FnMut(&mut dyn crate::sim_input::SimInput) -> bool,
    ) -> bool {
        for dev in self.attached_devices.iter_mut() {
            if let Some(si) = dev.as_sim_input_mut() {
                if f(si) {
                    return true;
                }
            }
        }
        false
    }

    fn for_each_attached_device(&self, f: &mut dyn FnMut(crate::inspect::AttachedDeviceRef<'_>)) {
        for dev in &self.attached_devices {
            crate::inspect::visit_spi_device(&**dev, f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simple SpiDevice that records every byte received.
    #[derive(Default)]
    struct Recorder {
        bytes: Vec<u8>,
        cs_low: u32,
        cs_high: u32,
    }
    impl SpiDevice for Recorder {
        fn cs_select(&mut self) {
            self.cs_low += 1;
        }
        fn cs_release(&mut self) {
            self.cs_high += 1;
        }
        fn transfer(&mut self, mosi: u8) -> u8 {
            self.bytes.push(mosi);
            0
        }
        fn cs_pin(&self) -> &str {
            "GPIO5"
        }
        fn as_any(&self) -> Option<&dyn std::any::Any> {
            Some(self)
        }
        fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
            Some(self)
        }
    }

    fn write32(spi: &mut Esp32Spi, off: u64, value: u32) {
        spi.write_u32(off, value).unwrap();
    }

    fn read32(spi: &Esp32Spi, off: u64) -> u32 {
        let mut acc = 0u32;
        for i in 0..4u64 {
            acc |= (spi.read(off + i).unwrap() as u32) << (i * 8);
        }
        acc
    }

    #[test]
    fn round_trips_user_and_user2() {
        let mut spi = Esp32Spi::new();
        write32(&mut spi, REG_USER, 0x1234_5678);
        write32(&mut spi, REG_USER2, 0xAB_CDEF);
        assert_eq!(read32(&spi, REG_USER), 0x1234_5678);
        assert_eq!(read32(&spi, REG_USER2), 0xAB_CDEF);
    }

    #[test]
    fn fifo_word_round_trip() {
        let mut spi = Esp32Spi::new();
        for i in 0..16u64 {
            write32(&mut spi, FIFO_START + i * 4, 0xAA_BB_CC_00 | i as u32);
        }
        for i in 0..16u64 {
            assert_eq!(read32(&spi, FIFO_START + i * 4), 0xAA_BB_CC_00 | i as u32);
        }
    }

    #[test]
    fn cmd_usr_streams_mosi_bytes_to_attached_device() {
        let mut spi = Esp32Spi::new();
        spi.push_device(Box::new(Recorder::default()));

        // Stream 5 bytes: 0x12, 0x34, 0x56, 0x78, 0x9A.
        write32(&mut spi, FIFO_START, 0x78_56_34_12); // bytes 0..3
        write32(&mut spi, FIFO_START + 4, 0x0000_009A); // byte 4

        write32(&mut spi, REG_USER, USER_USR_MOSI_BIT);
        write32(&mut spi, REG_MOSI_DLEN, (5 * 8) - 1);
        write32(&mut spi, REG_CMD, CMD_USR_BIT);

        // CMD should clear immediately (synchronous model).
        assert_eq!(read32(&spi, REG_CMD) & CMD_USR_BIT, 0);

        let rec = spi.attached_devices[0]
            .as_any()
            .unwrap()
            .downcast_ref::<Recorder>()
            .unwrap();
        assert_eq!(rec.bytes, vec![0x12, 0x34, 0x56, 0x78, 0x9A]);
        // CS is GPIO-controlled by firmware, not auto-pulsed per CMD.USR.
        assert_eq!(rec.cs_low, 0);
        assert_eq!(rec.cs_high, 0);
    }

    #[test]
    fn cmd_usr_without_usr_mosi_bit_does_not_send_bytes() {
        let mut spi = Esp32Spi::new();
        spi.push_device(Box::new(Recorder::default()));

        write32(&mut spi, FIFO_START, 0xDE_AD_BE_EF);
        write32(&mut spi, REG_USER, 0); // USR_MOSI cleared
        write32(&mut spi, REG_MOSI_DLEN, 32 - 1);
        write32(&mut spi, REG_CMD, CMD_USR_BIT);

        let rec = spi.attached_devices[0]
            .as_any()
            .unwrap()
            .downcast_ref::<Recorder>()
            .unwrap();
        assert!(rec.bytes.is_empty());
        assert_eq!(read32(&spi, REG_CMD) & CMD_USR_BIT, 0);
    }

    #[test]
    fn usr_rdid_fills_w0_with_jedec_id() {
        // memspi_host_read_id_hs: CMD_RDID, miso_len=3 → W0 LE mfg|type|cap.
        let mut spi = Esp32Spi::new();
        write32(&mut spi, REG_USER, USER_USR_COMMAND_BIT | USER_USR_MISO_BIT);
        write32(&mut spi, REG_USER2, CMD_RDID as u32); // opcode 0x9F
        write32(&mut spi, REG_MISO_DLEN, 24 - 1);
        write32(&mut spi, REG_CMD, CMD_USR_BIT);
        assert_eq!(read32(&spi, REG_CMD), 0, "USR auto-clears");
        assert_eq!(read32(&spi, FIFO_START), JEDEC_ID);
        // memspi_host_read_id_hs rejects 0 / 0xFFFFFF.
        assert_ne!(read32(&spi, FIFO_START) & 0x00FF_FFFF, 0);
        assert_ne!(read32(&spi, FIFO_START) & 0x00FF_FFFF, 0x00FF_FFFF);
    }

    #[test]
    fn dedicated_flash_rdid_fills_rd_status() {
        let mut spi = Esp32Spi::new();
        write32(&mut spi, REG_CMD, FLASH_RDID);
        assert_eq!(read32(&spi, REG_CMD), 0);
        assert_eq!(read32(&spi, REG_RD_STATUS), JEDEC_ID);
    }

    #[test]
    fn dedicated_wren_rdsr_sets_wel() {
        let mut spi = Esp32Spi::new();
        write32(&mut spi, REG_CMD, FLASH_WREN);
        write32(&mut spi, REG_CMD, FLASH_RDSR);
        let status = read32(&spi, REG_RD_STATUS);
        assert_eq!(status & STATUS_WEL as u32, STATUS_WEL as u32);
        assert_eq!(status & STATUS_WIP as u32, 0);
    }

    #[test]
    fn usr_rdsr_reports_not_busy() {
        let mut spi = Esp32Spi::new();
        write32(&mut spi, REG_USER, USER_USR_COMMAND_BIT | USER_USR_MISO_BIT);
        write32(&mut spi, REG_USER2, CMD_RDSR as u32);
        write32(&mut spi, REG_MISO_DLEN, 8 - 1);
        write32(&mut spi, REG_CMD, CMD_USR_BIT);
        assert_eq!(read32(&spi, FIFO_START) & 1, 0); // WIP clear
        assert_eq!(read32(&spi, REG_CMD), 0);
    }

    /// SPI1 with a 64 KiB erased backing, the way `flash_mmu` attaches it.
    fn flash_spi() -> (Esp32Spi, Arc<Mutex<Vec<u8>>>) {
        let flash = Arc::new(Mutex::new(vec![0xFFu8; 0x1_0000]));
        let mut spi = Esp32Spi::new();
        spi.set_flash_backing(flash.clone());
        (spi, flash)
    }

    /// ESP-IDF 5's `spi_flash_hal_common_command` on SPI1: command phase,
    /// 24-bit left-justified address padded with ones
    /// (`spi_flash_ll_set_usr_address`), MOSI data, then `CMD.USR`.
    fn usr_write(spi: &mut Esp32Spi, op: u8, addr: u32, data: &[u8]) {
        let mosi = if data.is_empty() {
            0
        } else {
            USER_USR_MOSI_BIT
        };
        write32(spi, REG_USER, USER_USR_COMMAND_BIT | (1 << 30) | mosi);
        write32(spi, REG_USER2, 0x7000_0000 | op as u32);
        write32(spi, REG_ADDR, (addr << 8) | 0xFF);
        if !data.is_empty() {
            write32(spi, REG_MOSI_DLEN, (data.len() as u32) * 8 - 1);
            for (i, chunk) in data.chunks(4).enumerate() {
                let mut w = [0u8; 4];
                w[..chunk.len()].copy_from_slice(chunk);
                write32(spi, FIFO_START + 4 * i as u64, u32::from_le_bytes(w));
            }
        }
        write32(spi, REG_CMD, CMD_USR_BIT);
        assert_eq!(read32(spi, REG_CMD), 0, "USR auto-clears");
    }

    /// Stock `Preferences.putUInt` on a classic ESP32 programs NVS with a USR
    /// page program (op 0x02) and reclaims pages with a USR sector erase
    /// (op 0x20). Both used to drive only the wire, so the driver saw `WIP`
    /// clear, reported success, and `getUInt` read the old value back.
    #[test]
    fn usr_page_program_and_sector_erase_reach_the_flash() {
        let (mut spi, flash) = flash_spi();
        usr_write(&mut spi, CMD_WREN, 0, &[]);
        usr_write(
            &mut spi,
            CMD_PAGE_PROGRAM,
            0x9020,
            &[0xAA, 0x55, 0x12, 0x34],
        );
        assert_eq!(
            &flash.lock().unwrap()[0x9020..0x9024],
            &[0xAA, 0x55, 0x12, 0x34]
        );
        assert_eq!(spi.flash_status & STATUS_WEL, 0, "program consumes WEL");

        // NOR program only clears bits.
        usr_write(&mut spi, CMD_WREN, 0, &[]);
        usr_write(&mut spi, CMD_PAGE_PROGRAM, 0x9020, &[0x0F]);
        assert_eq!(flash.lock().unwrap()[0x9020], 0x0A);

        usr_write(&mut spi, CMD_WREN, 0, &[]);
        usr_write(&mut spi, CMD_SECTOR_ERASE, 0x9000, &[]);
        assert!(flash.lock().unwrap()[0x9000..0xA000]
            .iter()
            .all(|&b| b == 0xFF));
    }

    #[test]
    fn usr_program_without_write_enable_is_ignored() {
        let (mut spi, flash) = flash_spi();
        usr_write(&mut spi, CMD_PAGE_PROGRAM, 0x9000, &[0x00]);
        assert_eq!(flash.lock().unwrap()[0x9000], 0xFF, "no WREN, no program");
    }

    /// `spi_flash_hal_program_page` (and the ROM) pack the dedicated
    /// `FLASH_PP` address as `(addr & 0xFFFFFF) | (len << 24)` and leave
    /// `MOSI_DLEN` alone.
    #[test]
    fn dedicated_page_program_decodes_the_packed_address() {
        let (mut spi, flash) = flash_spi();
        write32(&mut spi, FIFO_START, 0xDDCC_BBAA);
        write32(&mut spi, FIFO_START + 4, 0x0000_00EE);
        write32(&mut spi, REG_ADDR, 0x9040 | (5 << 24));
        write32(&mut spi, REG_CMD, FLASH_WREN);
        write32(&mut spi, REG_CMD, FLASH_PP);
        assert_eq!(read32(&spi, REG_CMD), 0);
        let f = flash.lock().unwrap();
        assert_eq!(&f[0x9040..0x9046], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
    }
}
